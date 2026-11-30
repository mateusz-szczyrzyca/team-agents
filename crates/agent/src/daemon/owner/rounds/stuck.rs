//! A member that sleeps with its item unfinished while its team does not: it is told how the crew stands, then its lead
//! is told, then the human. The whole-team watch ([`super::asleep`]) acts instead when every task of the team sleeps.

use std::collections::HashSet;
use std::time::Duration;

use agent_core::decide::stuck::{Sleeper, StuckStep, stuck_step};
use agent_core::ids::{AgentName, TaskId, TeamId};
use agent_core::kinds::Role;
use agent_core::log::LogEvent;
use agent_core::prompt::{TeamPrompt, Variables, VariablesError};
use agent_core::state::{ItemPhase, Run, RunEnd, RunState, Timestamp};
use agent_core::status::{RunOutcome, TaskStatus};
use agent_runtime::agentbus::{AgentBusError, DelegationStatus, InvestigationStatus, Outgoing};
use agent_runtime::team_prompts::RenderTeamTextError;

use super::super::{Owner, OwnerError};
use super::asleep::Found;
use super::{Announcement, AutopilotNotice, Lead, Pulls};

/// Why the text of a step cannot be made.
#[derive(Debug, thiserror::Error)]
enum StuckTextError {
    /// A variable of the text has no value or has a bad one.
    #[error("a variable of the text is bad")]
    Variables(#[from] VariablesError),
    /// The text is not loaded or does not render.
    #[error("the text cannot be rendered")]
    Render(#[from] RenderTeamTextError),
}

/// What one look needs of a member of the team, copied out of the state so that the owner can change it.
struct Candidate {
    /// The member's task.
    task: TaskId,
    /// The member's agent.
    agent: String,
    /// The status of the task.
    status: TaskStatus,
    /// When the member's last run ended and how; `None` while a run goes or when none has run.
    last: Option<(Timestamp, RunEnd)>,
    /// The number of the item in progress or being fixed that the member is the assignee of.
    item: Option<String>,
}

impl Candidate {
    /// Whether what made the member stuck is over: its last run ended with anything but `STATUS: SLEEPING`, or it has no
    /// item to finish. A run that goes keeps the count, because the member was woken by a step.
    fn is_over(&self) -> bool {
        self.item.is_none()
            || self.last.as_ref().is_some_and(|(_, end)| {
                !matches!(
                    end,
                    RunEnd::Reported {
                        outcome: RunOutcome::Sleeping
                    }
                )
            })
    }
}

/// The tasks that have a request on the bus that is not over.
#[derive(Debug, Default)]
struct Asking {
    /// The tasks with an investigation that is not over.
    investigating: HashSet<TaskId>,
    /// The tasks with a delegation to a worker that is not over.
    delegating: HashSet<TaskId>,
}

/// Why the requests of the bus cannot be read.
#[derive(Debug, thiserror::Error)]
#[error("the requests that are not over cannot be read from the bus")]
struct AskingError {
    /// The bus's failure.
    #[source]
    source: AgentBusError,
}

/// What one look at a team knows, for every member it acts on.
struct Context<'a> {
    /// The notices of the autopilot.
    pulls: &'a Pulls,
    /// The team.
    team_id: &'a TeamId,
    /// The team's lead.
    lead: &'a Lead,
    /// What the look at the team's sleep found.
    found: &'a Found,
    /// The time of the look.
    now: Timestamp,
}

/// Which step of the harness this is, as the log tells it.
const fn step_name(step: StuckStep) -> &'static str {
    match step {
        StuckStep::Nothing => "nothing",
        StuckStep::WakeMember => "wake_member",
        StuckStep::TellLead => "tell_lead",
        StuckStep::TellHuman => "tell_human",
    }
}

/// How long ago `at` was, zero when the clock stands before it.
fn since(now: Timestamp, at: Timestamp) -> Duration {
    // A clock that went back leaves nothing to wait for: the member is not taken for stuck on it.
    Duration::try_from(now.as_utc() - at.as_utc()).unwrap_or_default()
}

impl Owner {
    /// Acts on every member of `team_id` that sleeps on an unfinished item while the team as a whole does not.
    pub(super) async fn watch_stuck_members(&mut self, pulls: &Pulls, team_id: &TeamId) -> Result<(), OwnerError> {
        let candidates = self.stuck_candidates(team_id);
        self.forget_steps_of_members_that_moved_on(&candidates).await?;
        let Some(found) = self.look_at_sleep(team_id) else {
            return Ok(());
        };
        let lead = self.lead_of(team_id)?;
        let now = Timestamp::now(&self.parts.clock)?;
        let context = Context {
            pulls,
            team_id,
            lead: &lead,
            found: &found,
            now,
        };
        // The bus is asked only when a member could be stuck and a step is left to take: most looks find none.
        let none = Asking::default();
        if !candidates
            .iter()
            .any(|candidate| self.has_step(candidate, &context, &none))
        {
            return Ok(());
        }
        let asking = match self.open_requests().await {
            Ok(asking) => asking,
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::BusDown.as_str(),
                    team = %team_id,
                    error = %agent_runtime::process::error_chain(&error),
                    "the requests of the bus cannot be read: stuck members are looked at again at the next look"
                );
                return Ok(());
            }
        };
        for candidate in &candidates {
            let step = self.step_of(candidate, &context, &asking);
            self.act_on_stuck(&context, candidate, step).await?;
        }
        Ok(())
    }

    /// Whether `candidate` has a step to take, given `asking`: the human is told once, so that step is not left when the
    /// notice was sent.
    fn has_step(&self, candidate: &Candidate, context: &Context<'_>, asking: &Asking) -> bool {
        match self.step_of(candidate, context, asking) {
            StuckStep::Nothing => false,
            StuckStep::WakeMember | StuckStep::TellLead => true,
            StuckStep::TellHuman => candidate.last.as_ref().is_some_and(|(at, _)| {
                !self.watch.announced.contains(&Announcement::MemberStuck {
                    task: candidate.task.clone(),
                    since: *at,
                })
            }),
        }
    }

    /// The members of `team_id`, as far as a look at their sleep needs them.
    fn stuck_candidates(&self, team_id: &TeamId) -> Vec<Candidate> {
        let Some(team) = self.parts.state.team(team_id) else {
            return Vec::new();
        };
        team.crew()
            .roster()
            .into_iter()
            .filter(|(role, _)| *role == Role::Member)
            .map(|(_, member)| {
                let name = member.agent().name();
                let item = team
                    .items()
                    .iter()
                    .filter(|progress| {
                        team.round_of(progress.id())
                            .is_none_or(|round| round.delivered_by().is_none())
                    })
                    .find(|progress| {
                        matches!(
                            progress.phase(),
                            ItemPhase::InProgress { assignee, .. } | ItemPhase::Fixing { assignee, .. }
                                if assignee.as_str() == name
                        )
                    })
                    .map(|progress| progress.id().to_string());
                let last = match member.runs().last().map(Run::state) {
                    Some(RunState::Ended { at, end }) => Some((*at, end.clone())),
                    Some(RunState::Running) | None => None,
                };
                Candidate {
                    task: member.task().clone(),
                    agent: name.to_owned(),
                    status: member.status(),
                    last,
                    item,
                }
            })
            .collect()
    }

    /// Clears the steps taken for the members whose sleep is over: a count that outlives it would shorten the next one.
    async fn forget_steps_of_members_that_moved_on(&mut self, candidates: &[Candidate]) -> Result<(), OwnerError> {
        let over: Vec<&Candidate> = candidates
            .iter()
            .filter(|candidate| candidate.is_over() && self.parts.state.escalations().stuck_wakes(&candidate.task) > 0)
            .collect();
        if over.is_empty() {
            return Ok(());
        }
        for candidate in over {
            self.parts.state.escalations_mut().clear_stuck_wakes(&candidate.task);
        }
        self.save().await
    }

    /// The investigations and delegations of the bus that are not over, by the task that asked.
    async fn open_requests(&self) -> Result<Asking, AskingError> {
        let mut asking = Asking::default();
        for investigation in self
            .parts
            .bus
            .inv_open()
            .await
            .map_err(|source| AskingError { source })?
        {
            let over = matches!(
                investigation.status,
                Some(InvestigationStatus::Done | InvestigationStatus::Failed | InvestigationStatus::Rejected)
            );
            if !over {
                asking.investigating.insert(investigation.from_task);
            }
        }
        for request in self
            .parts
            .bus
            .helper_list(false)
            .await
            .map_err(|source| AskingError { source })?
        {
            if matches!(
                request.status,
                DelegationStatus::Queued | DelegationStatus::Starting | DelegationStatus::Running
            ) {
                asking.delegating.insert(request.from_task);
            }
        }
        Ok(asking)
    }

    /// What the harness does about `candidate` now.
    fn step_of(&self, candidate: &Candidate, context: &Context<'_>, asking: &Asking) -> StuckStep {
        let Context {
            team_id,
            lead,
            found,
            now,
            ..
        } = *context;
        let may_sleep = self.parts.settings.config.watchdog().asleep_minutes.as_duration();
        let escalations = self.parts.state.escalations();
        let team_quiet = self
            .parts
            .state
            .team(team_id)
            .and_then(|team| {
                team.crew()
                    .roster()
                    .iter()
                    .map(|(_, member)| match member.runs().last().map(Run::state) {
                        Some(RunState::Ended { at, .. }) => Some(*at),
                        Some(RunState::Running) => None,
                        None => Some(now),
                    })
                    .collect::<Option<Vec<Timestamp>>>()
            })
            .and_then(|times| times.into_iter().max())
            .map_or(Duration::ZERO, |at| since(now, at));
        stuck_step(&Sleeper {
            role: Role::Member,
            status: candidate.status,
            last_run: candidate.last.as_ref().map(|(_, end)| end),
            has_item: candidate.item.is_some(),
            open_investigation: asking.investigating.contains(&candidate.task),
            open_delegation: asking.delegating.contains(&candidate.task),
            quiet_for: candidate
                .last
                .as_ref()
                .map_or(Duration::ZERO, |(at, _)| since(now, *at)),
            steps_taken: escalations.stuck_wakes(&candidate.task),
            team: found.team(lead.done, team_quiet, may_sleep, escalations.asleep_wakes(team_id)),
        })
    }

    /// Does what `step` says about `candidate`.
    async fn act_on_stuck(
        &mut self,
        context: &Context<'_>,
        candidate: &Candidate,
        step: StuckStep,
    ) -> Result<(), OwnerError> {
        let Context {
            pulls,
            team_id,
            lead,
            found,
            now,
        } = *context;
        let Some(item) = candidate.item.as_deref() else {
            return Ok(());
        };
        let Some((at, _)) = candidate.last.as_ref() else {
            return Ok(());
        };
        let minutes = (since(now, *at).as_secs() / 60).to_string();
        let values = Variables::new()
            .with("item", item)
            .and_then(|values| values.with("minutes", minutes.as_str()))
            .and_then(|values| values.with("tasks", found.tasks.join("\n")));
        let steps = self.parts.state.escalations().stuck_wakes(&candidate.task);
        match step {
            StuckStep::Nothing => return Ok(()),
            StuckStep::WakeMember => {
                let text = values
                    .map_err(StuckTextError::from)
                    .and_then(|values| Ok(self.parts.team_texts.render(TeamPrompt::MemberStuck, &values)?));
                if !self.tell_task(&candidate.task, &candidate.task, text).await {
                    return Ok(());
                }
            }
            StuckStep::TellLead => {
                let text = values
                    .and_then(|values| values.with("member", candidate.agent.as_str()))
                    .map_err(StuckTextError::from)
                    .and_then(|values| Ok(self.parts.team_texts.render(TeamPrompt::LeadMemberStuck, &values)?));
                if !self.tell_task(&candidate.task, &lead.task, text).await {
                    return Ok(());
                }
            }
            StuckStep::TellHuman => {
                let announcement = Announcement::MemberStuck {
                    task: candidate.task.clone(),
                    since: *at,
                };
                if self.watch.announced.insert(announcement) {
                    let values = values
                        .and_then(|values| values.with("team", team_id.as_str()))
                        .and_then(|values| values.with("member", candidate.agent.as_str()))
                        .and_then(|values| values.with("lead", lead.task.as_str()));
                    self.tell_human(pulls, AutopilotNotice::MemberStuck, values, lead, now);
                }
            }
        }
        tracing::info!(
            event = LogEvent::ChecksDecided.as_str(),
            outcome = "member_stuck",
            step = step_name(step),
            team = %team_id,
            task = %candidate.task,
            steps,
            "a member sleeps with its item unfinished while its team does not"
        );
        if step != StuckStep::TellHuman {
            self.parts
                .state
                .escalations_mut()
                .count_stuck_wake(candidate.task.clone());
            self.save().await?;
        }
        Ok(())
    }

    /// Puts `text` on the bus for `to`, from the harness; whether it was sent. A text that cannot be made, or a bus that
    /// does not answer, is logged and leaves the step for the next look.
    async fn tell_task(&self, member: &TaskId, to: &TaskId, text: Result<String, StuckTextError>) -> bool {
        let text = match text {
            Ok(text) => text,
            Err(error) => {
                tracing::error!(
                    event = LogEvent::NotificationFailed.as_str(),
                    task = %member,
                    error = %agent_runtime::process::error_chain(&error),
                    "what a stuck member or its lead is told cannot be made"
                );
                return false;
            }
        };
        let (from, recipient): (AgentName, _) = match ("agentbus".parse(), self.recipient_of(to)) {
            (Ok(from), Ok(recipient)) => (from, recipient),
            (Err(error), _) => {
                tracing::error!(task = %member, error = %agent_runtime::process::error_chain(&error), "the harness has no name on the bus");
                return false;
            }
            (_, Err(error)) => {
                tracing::warn!(task = %to, error = %agent_runtime::process::error_chain(&error), "the recipient of a step for a stuck member is gone");
                return false;
            }
        };
        match self
            .parts
            .bus
            .send(
                &from,
                &recipient,
                &Outgoing::Chat {
                    text: text.trim_end().to_owned(),
                },
            )
            .await
        {
            Ok(_) => true,
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::BusDown.as_str(),
                    task = %to,
                    error = %agent_runtime::process::error_chain(&error),
                    "cannot tell a stuck member or its lead: tried again at the next look"
                );
                false
            }
        }
    }
}
