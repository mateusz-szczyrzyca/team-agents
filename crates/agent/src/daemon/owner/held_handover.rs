//! Handover of queued tasks whose account is held or paused past `[replacement] limit_wait_minutes`.
//!
//! Reuses the refusal replacement pick so a member, lead or solo task waiting for a long-held or long-paused account
//! goes to a free agent of another account instead of sitting queued for days.

use std::collections::BTreeMap;

use agent_core::config::AccountName;
use agent_core::decide::account_hold::held_until;
use agent_core::decide::replacement::refused::{Pick, Request, pick};
use agent_core::decide::slot::Queued;
use agent_core::ids::{AgentName, TaskId};
use agent_core::kinds::{Role, Tier};
use agent_core::state::Timestamp;

use super::{Located, Notice, Owner, OwnerError};

/// How long the owner waits before retrying a held-account handover after no free agent was found.
pub(super) const HELD_HANDOVER_RETRY: time::Duration = time::Duration::minutes(10);

/// The owned outcome of running [`pick`] for a task that needs a replacement agent.
pub(super) enum RefusalPick {
    /// A free candidate was chosen to take the task over.
    Agent {
        /// The replacement agent.
        new_agent: AgentName,
        /// The provider identity of the replaced agent.
        refused_provider: String,
    },
    /// No candidate is free now, or `[replacement] replacements` is exhausted.
    NoneFree {
        /// The earliest time a refused candidate returns; `None` when none is refused.
        earliest_return: Option<Timestamp>,
        /// The provider identity of the replaced agent.
        refused_provider: String,
    },
}

impl Owner {
    /// Builds a [`Request`] for `task` (currently held by `agent`) at `now` and runs [`pick`].
    pub(super) fn pick_refusal_replacement(
        &self,
        task: &TaskId,
        located: &Located,
        agent: &AgentName,
        now: Timestamp,
    ) -> Result<RefusalPick, OwnerError> {
        let config = &self.parts.settings.config;
        let replacement = self.replacement_of_task(task)?;
        let found = self
            .parts
            .state
            .find_task(task)
            .ok_or_else(|| OwnerError::LostTask { task: task.clone() })?;
        let team_names: Vec<AgentName> = found
            .team
            .crew()
            .roster()
            .into_iter()
            .map(|(_, member)| member)
            .chain(found.team.reviewers())
            .map(|member| member.agent().agent_name().clone())
            .collect();
        let refused_provider = self.refusal_provider(agent).unwrap_or(agent.as_str()).to_owned();
        // A holder count larger than u32 already exhausts every permitted budget.
        let taken_over = u32::try_from(found.member.harness_takeovers()).unwrap_or(u32::MAX);
        let replacements_exhausted = taken_over >= replacement.replacements().get();
        let holder_tier = found.member.agent().tier();
        let going = self.all_runs_going();
        let replacement_agents = self.refusal_candidates(replacement.agents(), holder_tier, &going, now);
        let normal_agents = self.refusal_candidates(config.normal_agents(), holder_tier, &going, now);
        let inv_names: Vec<AgentName> = config.general_investigators().map(AgentName::from).collect();
        let investigators = self.refusal_candidates(&inv_names, holder_tier, &going, now);
        let request = Request {
            role: located.role,
            team: &team_names,
            refused_provider: &refused_provider,
            replacement_agents: &replacement_agents,
            normal_agents: &normal_agents,
            investigators: &investigators,
            now,
            replacements_exhausted,
        };

        Ok(match pick(&request) {
            Pick::Agent(new_agent) => RefusalPick::Agent {
                new_agent: new_agent.clone(),
                refused_provider,
            },
            Pick::NoneFree { earliest_return } => RefusalPick::NoneFree {
                earliest_return,
                refused_provider,
            },
        })
    }

    /// The later of the hold end and the pause end for `agent`'s account at `now`; `None` when the account is neither
    /// held nor paused.
    fn account_unavailable_until(
        &self,
        agent: &str,
        held: &BTreeMap<AccountName, Timestamp>,
        now: Timestamp,
    ) -> Option<Timestamp> {
        let hold_end = self
            .account_named(agent)
            .and_then(|account| held.get(&account).copied());
        let pause_end = self.account_paused_until(agent, now);
        match (hold_end, pause_end) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (Some(a), None) | (None, Some(a)) => Some(a),
            (None, None) => None,
        }
    }

    /// The tasks of `waiting` that [`Owner::startable`] left out only because their account is paused or held (and not
    /// because of the refused-agent filter), paired with the later of their hold end and pause end.
    pub(super) fn account_blocked_waiting(&self, waiting: &[Queued], now: Timestamp) -> Vec<(Queued, Timestamp)> {
        let refused = self.parts.state.refused_agents_at(now);
        let held = held_until(&self.parts.state, &self.parts.settings.config, now);
        waiting
            .iter()
            .filter(|item| !self.refused_for_start(item, &refused))
            .filter_map(|item| {
                self.account_unavailable_until(item.agent.as_str(), &held, now)
                    .map(|end| (item.clone(), end))
            })
            .collect()
    }

    /// Tries to hand over each queued task in `account_blocked` whose account is held or paused past
    /// `[replacement] limit_wait_minutes`, returning the tasks that were handed over so they can start in the same
    /// pass. Pre-mutation lookup failures on one task are logged and skipped so the remaining queued tasks still run;
    /// handover and persistence errors propagate so the daemon's fail-on-save contract holds.
    pub(super) async fn hand_over_held_tasks(
        &mut self,
        account_blocked: Vec<(Queued, Timestamp)>,
        now: Timestamp,
    ) -> Result<Vec<Queued>, OwnerError> {
        let wait_limit =
            time::Duration::minutes(i64::from(self.parts.settings.config.replacement().limit_wait_minutes()));
        let mut handed_over = Vec::new();
        for (item, end) in account_blocked {
            if let Some(queued) = self.try_hand_over_held_task(&item, end, wait_limit, now).await? {
                handed_over.push(queued);
            }
        }
        Ok(handed_over)
    }

    /// Attempts a held-account handover for a single queued `item` blocked until `end`. Pre-mutation lookup failures
    /// are logged and skipped (`Ok(None)`); handover mutation and persistence failures are returned as `Err`.
    async fn try_hand_over_held_task(
        &mut self,
        item: &Queued,
        end: Timestamp,
        wait_limit: time::Duration,
        now: Timestamp,
    ) -> Result<Option<Queued>, OwnerError> {
        if item.tier == Tier::Worker {
            return Ok(None);
        }
        if end.as_utc() - now.as_utc() <= wait_limit {
            return Ok(None);
        }
        let located = match self.locate(&item.task) {
            Ok(located) => located,
            // Pre-mutation lookup failure: log and skip this task so the remaining queued tasks still run.
            Err(error) => {
                tracing::warn!(
                    task = %item.task,
                    team = %item.team,
                    agent = %item.agent,
                    error = %agent_runtime::process::error_chain(&error),
                    "held-account handover lookup failed; skipping task for this pass"
                );
                return Ok(None);
            }
        };
        if located.role == Role::Reviewer {
            return Ok(None);
        }
        if self
            .held_handover_tries
            .get(&item.task)
            .is_some_and(|last| now.as_utc() - last.as_utc() < HELD_HANDOVER_RETRY)
        {
            return Ok(None);
        }
        let replacement = match self.pick_refusal_replacement(&item.task, &located, &item.agent, now) {
            Ok(replacement) => replacement,
            // Pre-mutation pick failure: log and skip this task so the remaining queued tasks still run.
            Err(error) => {
                tracing::warn!(
                    task = %item.task,
                    team = %item.team,
                    agent = %item.agent,
                    error = %agent_runtime::process::error_chain(&error),
                    "held-account handover candidate pick failed; skipping task for this pass"
                );
                return Ok(None);
            }
        };
        match replacement {
            RefusalPick::Agent {
                new_agent,
                refused_provider,
            } => {
                self.held_handover_tries.remove(&item.task);
                self.hand_over_refused_task(&item.task, &new_agent, &located, &item.agent, end, now)?;
                let notice = Notice::AgentChanged {
                    refused_agent: item.agent.clone(),
                    refused_provider,
                    return_at: end,
                    new_agent: new_agent.clone(),
                };
                self.commit(&item.task, &located, now, Vec::new(), Some(notice)).await?;
                Ok(self.parts.state.find_task(&item.task).map(|found| Queued {
                    task: item.task.clone(),
                    team: item.team.clone(),
                    agent: new_agent,
                    tier: found.member.agent().tier(),
                }))
            }
            RefusalPick::NoneFree { .. } => {
                self.held_handover_tries.insert(item.task.clone(), now);
                Ok(None)
            }
        }
    }
}
