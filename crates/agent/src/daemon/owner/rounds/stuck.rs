//! A member that sleeps with its item unfinished while its team does not: it is told how the crew stands, then its lead
//! is told, then the human. The whole-team watch ([`super::asleep`]) acts instead when every task of the team sleeps.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use agent_core::decide::stuck::{Sleeper, StuckStep, stuck_step};
use agent_core::ids::{AgentName, TaskId, TeamId};
use agent_core::kinds::Role;
use agent_core::log::LogEvent;
use agent_core::plan::StepState;
use agent_core::prompt::{TeamPrompt, Variables, VariablesError};
use agent_core::state::{ItemPhase, ItemProgress, Run, RunEnd, RunState, Team, Timestamp};
use agent_core::status::{RunOutcome, TaskStatus};
use agent_runtime::agentbus::{AgentBusError, DelegationStatus, InvestigationStatus, Outgoing};
use agent_runtime::team_prompts::RenderTeamTextError;

use super::super::{Owner, OwnerError};
use super::asleep::Found;
use super::{Announcement, AutopilotNotice, Lead, Pulls};
use crate::daemon::pr::sent_back_at;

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

/// Whether the text of a step reached the bus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Delivery {
    /// The bus took the message.
    Delivered,
    /// The message was not sent; the step is left for the next look.
    Failed,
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
    /// The number of the item in progress or being fixed that the member is the assignee of and has not reported done
    /// since it was last sent back.
    item: Option<String>,
    /// The member's latest gate, as far as the stuck check needs it.
    gate: GateWait,
}

/// The member's latest gate, as the stuck check sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GateWait {
    /// The member has no open gate and none was answered in the current wait.
    None,
    /// The member asked for a gate that has not been answered: it waits for its own gate.
    Open,
    /// The member's latest gate was answered at this time: quiet time starts from it when later than the run's end.
    Answered(Timestamp),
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

    /// When the member's quiet time for the stuck check starts: its run's end, or its gate's answer when that is later.
    fn quiet_since(&self) -> Option<Timestamp> {
        let (at, _) = self.last.as_ref()?;
        match self.gate {
            GateWait::Answered(answered) if answered.as_utc() > at.as_utc() => Some(answered),
            GateWait::Answered(_) | GateWait::None | GateWait::Open => Some(*at),
        }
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

/// The shared request read, including failures reported by eligible team watches.
#[derive(Debug, Default)]
enum Observation {
    /// No request read has completed yet.
    #[default]
    Unavailable,
    /// Open requests read successfully for this look.
    Available(Asking),
    /// A failed read retained for reporting in each eligible team's scope.
    Failed(AskingError),
}

/// One bus observation shared by every team, and the end of each team's latest delegation stretch.
#[derive(Debug, Default)]
pub(super) struct Requests {
    /// The current read; an unavailable or failed read keeps the ordinary whole-team sleep behavior.
    observation: Observation,
    /// Teams with at least one open delegation at the last successful observation.
    active: HashSet<TeamId>,
    /// When each team's last open delegation was first observed to have ended.
    ended: HashMap<TeamId, Timestamp>,
}

impl Requests {
    /// Drops quiet-time floors for teams that no longer have an open watch.
    pub(super) fn retain_quiet_teams(&mut self, mut keep: impl FnMut(&TeamId) -> bool) {
        self.ended.retain(|team, _| keep(team));
    }

    /// Reports why a sleeping team's decision cannot account for worker requests.
    pub(super) fn warn_sleep_failure(&self, team: &TeamId) {
        if let Observation::Failed(error) = &self.observation {
            tracing::warn!(
                event = LogEvent::BusDown.as_str(),
                team = %team,
                error = %agent_runtime::process::error_chain(error),
                "the requests of the bus cannot be read: checking the sleeping team without worker requests"
            );
        }
    }

    /// Whether this task owns an open delegation in the current observation.
    pub(super) fn delegates(&self, task: &TaskId) -> bool {
        match &self.observation {
            Observation::Available(asking) => asking.delegating.contains(task),
            Observation::Unavailable | Observation::Failed(_) => false,
        }
    }

    /// Whether the team's worker activity prevents a team-asleep escalation.
    pub(super) fn keeps_awake(&self, team: &TeamId) -> bool {
        match self.observation {
            Observation::Available(_) => self.active.contains(team),
            Observation::Unavailable | Observation::Failed(_) => false,
        }
    }

    /// The new quiet-time floor, when the bus observation is available.
    pub(super) fn quiet_since(&self, team: &TeamId) -> Option<Timestamp> {
        match self.observation {
            Observation::Available(_) => self.ended.get(team).copied(),
            Observation::Unavailable | Observation::Failed(_) => None,
        }
    }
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

/// Whether a run of `runs` for the round of `progress`, an item of `team`, ended with `STATUS: DONE` since the item was
/// last sent back: the member finished it and waits for its lead to take it, which is no sleep on unfinished work. A fix
/// pass or a return of the lead after that run started asks something new of the member.
fn reported_done(team: &Team, progress: &ItemProgress, runs: &[Run]) -> bool {
    let Some(round) = team.round_of(progress.id()) else {
        return false;
    };
    let sent_back = sent_back_at(progress);
    runs.iter().any(|run| {
        run.rounds().contains(round.id())
            && sent_back.is_none_or(|at| run.started_at() >= at)
            && matches!(
                run.state(),
                RunState::Ended {
                    end: RunEnd::Reported {
                        outcome: RunOutcome::Done
                    },
                    ..
                }
            )
    })
}

impl Owner {
    /// Acts on every member of `team_id` that sleeps on an unfinished item while the team as a whole does not.
    pub(super) async fn watch_stuck_members(&mut self, pulls: &Pulls, team_id: &TeamId) -> Result<(), OwnerError> {
        if matches!(self.watch.requests.observation, Observation::Unavailable) {
            self.observe_open_requests().await?;
        }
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
        let none = Asking::default();
        if !candidates
            .iter()
            .any(|candidate| self.has_step(candidate, &context, &none))
        {
            return Ok(());
        }
        let asking = match &self.watch.requests.observation {
            Observation::Available(asking) => asking,
            Observation::Unavailable => return Ok(()),
            Observation::Failed(error) => {
                tracing::warn!(
                    event = LogEvent::BusDown.as_str(),
                    team = %team_id,
                    error = %agent_runtime::process::error_chain(error),
                    "the requests of the bus cannot be read: stuck members are looked at again at the next look"
                );
                return Ok(());
            }
        };
        let steps: Vec<_> = candidates
            .iter()
            .filter(|candidate| self.has_step(candidate, &context, asking))
            .map(|candidate| (candidate, self.step_of(candidate, &context, asking)))
            .collect();
        for (candidate, step) in steps {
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
            StuckStep::TellHuman => candidate.item.as_deref().is_some_and(|item| {
                !self.watch.announced.contains(&Announcement::MemberStuck {
                    task: candidate.task.clone(),
                    item: item.to_owned(),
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
                // A member that marked every step of its plan done has finished its work: it has no unfinished item,
                // so it takes no step and its count of steps is cleared like that of any member whose sleep is over.
                let plan_done = self
                    .task_plans
                    .get(member.task())
                    .is_some_and(|steps| !steps.is_empty() && steps.iter().all(|step| step.mark == StepState::Done));
                let item = if plan_done {
                    None
                } else {
                    team.items()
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
                            ) && !reported_done(team, progress, member.runs())
                        })
                        .map(|progress| progress.id().to_string())
                };
                let last = match member.runs().last().map(Run::state) {
                    Some(RunState::Ended { at, end }) => Some((*at, end.clone())),
                    Some(RunState::Running) | None => None,
                };
                let gate = if self.has_open_gate_span(member.task()) {
                    GateWait::Open
                } else {
                    self.shift_tracking
                        .gate_spans
                        .get(member.task())
                        .and_then(|spans| spans.iter().filter_map(|span| span.answered_at).max())
                        .map_or(GateWait::None, GateWait::Answered)
                };
                Candidate {
                    task: member.task().clone(),
                    agent: name.to_owned(),
                    status: member.status(),
                    last,
                    item,
                    gate,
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

    /// Reads open requests once before looking at all teams, preserving a full quiet interval after worker activity.
    pub(in crate::daemon::owner) async fn observe_open_requests(&mut self) -> Result<(), OwnerError> {
        let asking = match self.open_requests().await {
            Ok(asking) => asking,
            Err(error) => {
                self.watch.requests.observation = Observation::Failed(error);
                return Ok(());
            }
        };
        let active: HashSet<_> = asking
            .delegating
            .iter()
            .filter_map(|task| {
                self.parts
                    .state
                    .find_task(task)
                    .map(|found| found.team.id().clone())
                    .or_else(|| self.pool_dispatch.run_teams.get(task).cloned())
            })
            .collect();
        if self.watch.requests.active.difference(&active).next().is_some() {
            let now = Timestamp::now(&self.parts.clock)?;
            for team in self.watch.requests.active.difference(&active) {
                self.watch.requests.ended.insert(team.clone(), now);
            }
        }
        self.watch.requests.active = active;
        self.watch.requests.observation = Observation::Available(asking);
        Ok(())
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
        if candidate.gate == GateWait::Open {
            return StuckStep::Nothing;
        }
        let Context {
            team_id,
            lead,
            found,
            now,
            ..
        } = *context;
        let may_sleep = self.parts.settings.config.watchdog().asleep_minutes.as_duration();
        let escalations = self.parts.state.escalations();
        let team_quiet = found.quiet_since.map_or(Duration::ZERO, |at| since(now, at));
        stuck_step(&Sleeper {
            role: Role::Member,
            status: candidate.status,
            last_run: candidate.last.as_ref().map(|(_, end)| end),
            has_item: candidate.item.is_some(),
            open_investigation: asking.investigating.contains(&candidate.task),
            open_delegation: asking.delegating.contains(&candidate.task),
            quiet_for: candidate.quiet_since().map_or(Duration::ZERO, |at| since(now, at)),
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
        let Some(at) = candidate.quiet_since() else {
            return Ok(());
        };
        let minutes = (since(now, at).as_secs() / 60).to_string();
        let steps = self.parts.state.escalations().stuck_wakes(&candidate.task);
        match step {
            StuckStep::Nothing => return Ok(()),
            StuckStep::WakeMember | StuckStep::TellLead => {
                match self.tell_step(context, candidate, item, &minutes, step).await {
                    Ok(Delivery::Delivered) => {}
                    Ok(Delivery::Failed) => return Ok(()),
                    Err(error) => {
                        tracing::error!(
                            event = LogEvent::NotificationFailed.as_str(),
                            task = %candidate.task,
                            error = %agent_runtime::process::error_chain(&error),
                            "what a stuck member or its lead is told cannot be made"
                        );
                        return Ok(());
                    }
                }
            }
            StuckStep::TellHuman => {
                let announcement = Announcement::MemberStuck {
                    task: candidate.task.clone(),
                    item: item.to_owned(),
                };
                // Further SLEEPING runs on this item have nothing to notify or log.
                if !self.watch.announced.insert(announcement) {
                    return Ok(());
                }
                let values = Variables::new()
                    .with("item", item)
                    .and_then(|values| values.with("minutes", minutes.as_str()))
                    .and_then(|values| values.with("tasks", found.tasks.join("\n")))
                    .and_then(|values| values.with("team", team_id.as_str()))
                    .and_then(|values| values.with("member", candidate.agent.as_str()))
                    .and_then(|values| values.with("lead", lead.task.as_str()));
                self.tell_human(pulls, AutopilotNotice::MemberStuck, values, lead, now);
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

    /// Makes the text of `step` (the member's own or the lead's) and puts it on the bus.
    async fn tell_step(
        &self,
        context: &Context<'_>,
        candidate: &Candidate,
        item: &str,
        minutes: &str,
        step: StuckStep,
    ) -> Result<Delivery, StuckTextError> {
        let values = Variables::new()
            .with("item", item)
            .and_then(|values| values.with("minutes", minutes))
            .and_then(|values| values.with("tasks", context.found.tasks.join("\n")))?;
        let (prompt, to, values) = if step == StuckStep::WakeMember {
            (TeamPrompt::MemberStuck, &candidate.task, values)
        } else {
            (
                TeamPrompt::LeadMemberStuck,
                &context.lead.task,
                values.with("member", candidate.agent.as_str())?,
            )
        };
        let text = self.parts.team_texts.render(prompt, &values)?;
        Ok(self.put_on_bus(&candidate.task, to, &text).await)
    }

    /// Puts `text` on the bus for `to`, from the harness. A bus that does not answer, or a recipient that is gone, is
    /// logged and leaves the step for the next look.
    async fn put_on_bus(&self, member: &TaskId, to: &TaskId, text: &str) -> Delivery {
        let (from, recipient): (AgentName, _) = match ("agentbus".parse(), self.recipient_of(to)) {
            (Ok(from), Ok(recipient)) => (from, recipient),
            (Err(error), _) => {
                tracing::error!(task = %member, error = %agent_runtime::process::error_chain(&error), "the harness has no name on the bus");
                return Delivery::Failed;
            }
            (_, Err(error)) => {
                tracing::warn!(task = %to, error = %agent_runtime::process::error_chain(&error), "the recipient of a step for a stuck member is gone");
                return Delivery::Failed;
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
            Ok(_) => Delivery::Delivered,
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::BusDown.as_str(),
                    task = %to,
                    error = %agent_runtime::process::error_chain(&error),
                    "cannot tell a stuck member or its lead: tried again at the next look"
                );
                Delivery::Failed
            }
        }
    }
}

#[cfg(test)]
#[path = "tests/request_watch.rs"]
mod request_watch_tests;
