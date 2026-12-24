//! What the owner records in the history: a team starting, a round opening, a run starting and ending, a control used
//! while a run is going. Each is handed to the history after the state holds it; the history never refuses or delays.

use agent_core::cli::ActivityEvent;
use agent_core::decide::control::DecidedBy;
use agent_core::history::{
    AgentIdentity, EventKind, EventRecord, HistoryEvent, LostCause, LostKind, Record, RunEndRecord, RunStart, RunWhy,
};
use agent_core::ids::{ItemId, RoundId, RunId, TaskId, TeamId};
use agent_core::log::LogEvent;
use agent_core::protocol::RunRequest;
use agent_core::state::{ItemPhase, RunState, Timestamp};
use agent_runtime::history::CaptureKind;
use agent_runtime::process::error_chain;

use super::start::{Plan, work_branch};
use super::{Outcome, Owner, OwnerError, RunEnd, RunVerdict};
use crate::daemon::history::{round_opening, team_start};

/// Why the daemon could not build the event that starts a fix pass.
#[derive(Debug, thiserror::Error)]
enum FixPassCaptureError {
    /// The run's plan carries none of the reviewers' findings.
    #[error("the fix pass has no findings in its plan")]
    MissingFindings,
    /// The state has no item in a fix pass for the run's agent.
    #[error("no item is in a fix pass for the run's agent")]
    NoFixingItem,
}

/// The decider to store in the history: the human is the default, so a human row is written as it always was.
pub(super) fn recorded_decider(decided_by: &DecidedBy) -> Option<DecidedBy> {
    match decided_by {
        DecidedBy::Human => None,
        DecidedBy::Supervisor { .. } | DecidedBy::Run { .. } => Some(decided_by.clone()),
    }
}

impl Owner {
    /// Records `event` of `team` for `rounds` at the time the clock gives; a time the clock cannot give is a record lost.
    pub(super) fn record_event(&self, team: &TeamId, rounds: Vec<RoundId>, event: HistoryEvent) {
        if self.history.is_disabled() {
            return;
        }
        match Timestamp::now(&self.parts.clock) {
            Ok(at) => self.record_event_at(at, team, rounds, event),
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::HistoryRecordIncomplete.as_str(),
                    team = %team,
                    error = %error_chain(&error),
                    "the clock gives a time that cannot be recorded: the history has no record of an event"
                );
                self.history.capture_failed(CaptureKind::Clock, &error);
                if let Some(found) = self.parts.state.team(team).filter(|_| self.history.is_writing()) {
                    let event = HistoryEvent::Lost {
                        task: None,
                        what: LostKind::Event(event.kind()),
                        cause: LostCause::CaptureClock,
                        detail: error_chain(&error),
                    };
                    self.record_event_at(found.created_at(), team, rounds, event);
                }
            }
        }
    }

    /// Records `event` of `team` for `rounds` as having happened at `at`.
    pub(super) fn record_event_at(&self, at: Timestamp, team: &TeamId, rounds: Vec<RoundId>, event: HistoryEvent) {
        let step = super::checkpoint::Step::of(&event);
        let queued = rounds.clone();
        let record = EventRecord {
            at,
            team: team.clone(),
            rounds,
            event,
        };
        self.history.record(Record::Event(Box::new(record)));
        self.checkpoints_after(at, team, &queued, &step);
    }

    /// Counts an unbuildable fix-pass event under its capture cause and leaves a loss note in its round.
    fn fix_pass_capture_failed(
        &self,
        task: &TaskId,
        team: &TeamId,
        rounds: &[RoundId],
        at: Timestamp,
        problem: &FixPassCaptureError,
    ) {
        self.history.capture_event_failed(problem);
        if !self.history.is_writing() {
            return;
        }
        self.record_event_at(
            at,
            team,
            rounds.to_vec(),
            HistoryEvent::Lost {
                task: Some(task.clone()),
                what: LostKind::Event(EventKind::FixPassStarted),
                cause: LostCause::CaptureEvent,
                detail: error_chain(problem),
            },
        );
    }

    /// The rounds of the `items` of `team`, each once, in the order of the items; an item with no round is told and left out.
    pub(super) fn rounds_of_items(&self, team: &TeamId, items: &[ItemId]) -> Vec<RoundId> {
        let mut rounds: Vec<RoundId> = Vec::new();
        for item in items {
            match self.round_of_item(team, *item) {
                Ok(round) if !rounds.contains(&round) => rounds.push(round),
                Ok(_) => {}
                Err(error) => {
                    tracing::warn!(
                        event = LogEvent::HistoryRecordIncomplete.as_str(),
                        team = %team,
                        item = %item,
                        error = %error_chain(&error),
                        "an item has no round: an event of the history is not linked to it"
                    );
                }
            }
        }
        rounds
    }

    /// The rounds the latest runs of `tasks` work for, each once, oldest first.
    pub(super) fn rounds_of_tasks(&self, tasks: &[TaskId]) -> Vec<RoundId> {
        let mut rounds: Vec<RoundId> = Vec::new();
        for task in tasks {
            let Some(found) = self.parts.state.find_task(task) else {
                continue;
            };
            for round in found.member.runs().last().map_or(&[][..], |run| run.rounds()) {
                if !rounds.contains(round) {
                    rounds.push(round.clone());
                }
            }
        }
        rounds
    }

    /// The text of the questions file `path` of `task`: what the human sees. A file that cannot be read is a record lost.
    pub(super) async fn questions_text(
        &self,
        at: Timestamp,
        team: &TeamId,
        task: &TaskId,
        path: &std::path::Path,
        kind: EventKind,
    ) -> Option<String> {
        if self.history.is_disabled() {
            return None;
        }
        match tokio::fs::read_to_string(path).await {
            Ok(text) => Some(text),
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::HistoryRecordIncomplete.as_str(),
                    task = %task,
                    error = %error_chain(&error),
                    "the questions file cannot be read: the history has no record of it"
                );
                self.history.capture_failed(CaptureKind::Questions, &error);
                if self.history.is_writing() {
                    let event = HistoryEvent::Lost {
                        task: Some(task.clone()),
                        what: LostKind::Event(kind),
                        cause: LostCause::CaptureQuestions,
                        detail: error_chain(&error),
                    };
                    self.record_event_at(at, team, self.rounds_of_tasks(std::slice::from_ref(task)), event);
                }
                None
            }
        }
    }

    /// Records the start of the team `team` that `request` asked for, and the rounds it opened with.
    pub(super) fn record_team_start(&self, request: &RunRequest, team: &TeamId) {
        if self.history.is_disabled() {
            return;
        }
        let Some(found) = self.parts.state.team(team) else {
            return;
        };
        let Some(base) = self
            .parts
            .settings
            .config
            .repo(found.repo())
            .map(|repo| &repo.base_branch)
        else {
            tracing::error!(
                event = LogEvent::ConfigurationNameMissing.as_str(),
                team = %team,
                kind = "repo",
                name = %found.repo(),
                "the repository of a new team is not in the configuration: the history has no record of the team"
            );
            self.history.record_lost();
            return;
        };
        match team_start(request, found, base, &self.parts.settings.config) {
            Ok(record) => self.history.record(Record::Team(Box::new(record))),
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::HistoryRecordIncomplete.as_str(),
                    team = %team,
                    error = %error_chain(&error),
                    "the plan of a new team cannot be explained: the history has no record of the team"
                );
                self.history.record_lost();
            }
        }
        for round in found.rounds() {
            self.record_round(team, round.id());
        }
    }

    /// Records the opening of `round` of `team`.
    pub(super) fn record_round(&self, team: &TeamId, round: &RoundId) {
        if self.history.is_disabled() {
            return;
        }
        let Some(found) = self.parts.state.team(team) else {
            return;
        };
        let Some(opening) = found.round(round).and_then(|round| round_opening(found, round)) else {
            tracing::warn!(
                event = LogEvent::HistoryRecordIncomplete.as_str(),
                team = %team,
                round = %round,
                "the item of a round is not in the task list: the history has no record of the round"
            );
            self.history.record_lost();
            return;
        };
        self.history.record(Record::Round(Box::new(opening)));
    }

    /// Records the start of the run `plan` carries out for `task`, which works for `rounds` because of `why`, at `at`.
    pub(super) fn record_run_start(&self, task: &TaskId, plan: &Plan, rounds: &[RoundId], why: RunWhy, at: Timestamp) {
        if self.history.is_disabled() {
            return;
        }
        let Some(found) = self.parts.state.find_task(task) else {
            return;
        };
        let (team, member) = (found.team, found.member);
        let branch = match work_branch(team, member) {
            Ok(branch) => branch,
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::HistoryRecordIncomplete.as_str(),
                    task = %task,
                    error = %error_chain(&error),
                    "the branch of a run cannot be told: the history has no record of the run"
                );
                self.history.record_lost();
                return;
            }
        };
        let participant = member.agent();
        let fix_pass = match &why {
            RunWhy::FixPass { number } => Some(*number),
            RunWhy::FirstRun
            | RunWhy::Item { .. }
            | RunWhy::WakeUp
            | RunWhy::Request { .. }
            | RunWhy::Review { .. }
            | RunWhy::SecondOpinion { .. }
            | RunWhy::AskHuman
            | RunWhy::VerdictMissing
            | RunWhy::Checks
            | RunWhy::Answers
            | RunWhy::ResumedByHuman
            | RunWhy::Continuation
            | RunWhy::TurnLimit => None,
        };
        // The findings a fix pass sends the team are what the autopilot added to the lead's prompt.
        if let Some(number) = fix_pass {
            if let Some(findings) = &plan.addition {
                let pr = team.items().iter().find_map(|progress| match progress.phase() {
                    ItemPhase::Fixing { assignee, pr, .. } if assignee.as_str() == participant.name() => {
                        Some(pr.number)
                    }
                    ItemPhase::Fixing { .. }
                    | ItemPhase::Pending
                    | ItemPhase::InProgress { .. }
                    | ItemPhase::InReview { .. }
                    | ItemPhase::Approved { .. }
                    | ItemPhase::Done { .. } => None,
                });
                if let Some(pr) = pr {
                    self.record_event_at(
                        at,
                        team.id(),
                        rounds.to_vec(),
                        HistoryEvent::FixPassStarted {
                            pr,
                            pass: number,
                            of: self.parts.settings.config_for(team.repo()).review().fix_passes,
                            findings: findings.clone(),
                        },
                    );
                } else {
                    tracing::warn!(
                        event = LogEvent::HistoryRecordIncomplete.as_str(),
                        task = %task,
                        pass = number.get(),
                        "no item is in a fix pass for the run's agent: the history has no record of the fix pass"
                    );
                    self.fix_pass_capture_failed(task, team.id(), rounds, at, &FixPassCaptureError::NoFixingItem);
                }
            } else {
                tracing::warn!(
                    event = LogEvent::HistoryRecordIncomplete.as_str(),
                    task = %task,
                    pass = number.get(),
                    "a fix pass has no findings in its plan: the history has no record of the fix pass"
                );
                self.fix_pass_capture_failed(task, team.id(), rounds, at, &FixPassCaptureError::MissingFindings);
            }
        }
        self.history.record(Record::Run(Box::new(RunStart {
            run: plan.run.clone(),
            team: team.id().clone(),
            task: task.clone(),
            at,
            agent: AgentIdentity {
                name: participant.name().to_owned(),
                tier: participant.tier(),
                cli: plan.job.cli,
                model: plan.job.model.clone(),
            },
            role: found.role,
            rounds: rounds.to_vec(),
            why,
            prompt: plan.job.prompt.clone(),
            worktree: plan.job.working_dir.clone(),
            branch,
            session: plan.recorded_session.clone(),
        })));
    }

    /// Records the start of a pool worker run.
    ///
    /// The job's steps land under this run.
    pub(super) fn record_pool_run_start(&mut self, run: RunStart) {
        self.remember_pool_base_task(&run);
        if self.history.is_disabled() {
            return;
        }
        self.history.record(Record::Run(Box::new(run)));
    }

    /// Records the end of the run of a pool worker, whose task is no member of a team, from how its job `outcome`
    /// ended; a run that was interrupted or failed ended with no status and no exit code, and a failed one has no
    /// final message of the agent (the engine's error is not what the agent said). A clock that was set back during
    /// the run must not end it before it `started`, when the request is still known.
    pub(super) fn record_pool_run_end(
        &self,
        run: &RunId,
        started: Option<Timestamp>,
        outcome: &Outcome,
    ) -> Result<(), OwnerError> {
        let now = Timestamp::now(&self.parts.clock)?;
        let at = pool_run_end_time(now, started);
        let (end, final_message) = pool_run_end(outcome);
        self.record_run_end(run, at, &end, final_message);
        Ok(())
    }

    /// Records how `run` ended at `at`, with the agent's `final_message`, and forgets the numbering of its steps.
    pub(super) fn record_run_end(
        &self,
        run: &RunId,
        at: Timestamp,
        end: &agent_core::state::RunEnd,
        final_message: Option<&str>,
    ) {
        self.record_run_end_with_cause(run, at, end, final_message, None);
    }

    /// Records a supplemental harness cause before forgetting the run's history scope.
    pub(super) fn record_run_end_with_cause(
        &self,
        run: &RunId,
        at: Timestamp,
        end: &agent_core::state::RunEnd,
        final_message: Option<&str>,
        cause: Option<agent_core::state::StopCause>,
    ) {
        self.history.record(Record::RunEnd(Box::new(RunEndRecord {
            run: run.clone(),
            at,
            end: end.clone(),
            final_message: final_message.map(str::to_owned),
        })));
        if let Some(cause) = cause {
            self.history.record(Record::RunStopCause {
                run: run.clone(),
                cause,
            });
        }
        self.history.finish_run(run);
    }

    /// Records the end of the runs that a restart found going: each was ended with no status and no exit code.
    pub(super) fn record_recovered_ends(&self, tasks: &[TaskId]) {
        for task in tasks {
            let Some(found) = self.parts.state.find_task(task) else {
                continue;
            };
            let Some(run) = found.member.runs().last() else {
                continue;
            };
            if let RunState::Ended { at, end } = run.state() {
                self.record_run_end(run.id(), *at, end, None);
            }
        }
    }

    /// Records `event`, a control of the human, as a step of the run of `task` that is going, if one is.
    pub(super) fn record_control_step(&self, task: &TaskId, at: Timestamp, event: &ActivityEvent) {
        let running = self
            .parts
            .state
            .find_task(task)
            .and_then(|found| found.member.current_run().map(|run| run.id().clone()));
        if let Some(run) = running {
            self.history.step(&run, at, event.clone());
        }
    }
}

/// The time a pool worker's run ended: `now`, and never before the `started` time of its request when that is known,
/// because a clock set back during the run would end the run before it began.
fn pool_run_end_time(now: Timestamp, started: Option<Timestamp>) -> Timestamp {
    started.map_or(now, |started| now.max(started))
}

/// How a pool worker's run ended, from its job's `outcome`, and the agent's final message to record with it. A run
/// that was interrupted or failed ended with no status and no exit code, and a failed one has no final message: the
/// engine's error is not what the agent said.
fn pool_run_end(outcome: &Outcome) -> (RunEnd, Option<&str>) {
    match outcome {
        Outcome::Verdict(verdict) => match verdict.as_ref() {
            RunVerdict::Finished(finished) => (finished.classified.end.clone(), finished.final_message.as_deref()),
            RunVerdict::Interrupted { .. } => (RunEnd::NoStatus { exit_code: None }, None),
        },
        Outcome::Failed(_) => (RunEnd::NoStatus { exit_code: None }, None),
    }
}

#[cfg(test)]
mod tests;
