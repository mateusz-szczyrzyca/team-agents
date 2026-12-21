//! The owner's side of `gate`: the task, the repository's gate and the run of the task are looked up and the gate is
//! put on the queue of the gate service, which answers the client when it has run.
//!
//! The owner never waits for a gate: the reply of the client goes with the job. While the gate waits and runs, the
//! task's run is held off the watchdog, and stopping or pausing the task stops its gate, even when the run that asked
//! for it has ended.

use std::str::FromStr;
use std::time::Duration;

use agent_core::config::{AbsolutePath, CommandLine, StageCheck, StageName};
use agent_core::decide::gate_wake::{GateEnd, GateWakeText, TriageSetting, WorkerPool, text_for};
use agent_core::decide::round_limit::HumanWait;
use agent_core::ids::{TaskId, TeamId};
use agent_core::kinds::Role;
use agent_core::prompt::{TeamPrompt, Variables};
use agent_core::protocol::{Failure, FailureKind, GateRequest, Reply};
use agent_core::state::{GateOutcome, GateResult, QuestionState, Run, RunEnd, RunState, Timestamp};
use agent_core::status::{RunOutcome, TaskStatus};
use agent_runtime::process::error_chain;
use agent_runtime::run::WatchdogHold;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use super::{Outbound, Owner, OwnerError, not_found};
use crate::daemon::gate::{GateJob, NotQueued, QUEUE};
use crate::daemon::team::BusJob;

/// Who asked for a gate: the task itself (`agent gate`), or the harness on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GateOrigin {
    /// Asked for by the task through `agent gate`; its end may wake the task.
    Requested,
    /// Started by the harness itself ([`Owner::own_gate`]); the harness handles its end directly.
    Own,
}

/// What the owner finds out about the gate of a task before it queues it.
struct Planned {
    /// The task's team.
    team: TeamId,
    /// The task's role in its team, read from the state with the task.
    role: Role,
    /// The task's worktree.
    worktree: AbsolutePath,
    /// The repository's gate command.
    command: CommandLine,
    /// The repository's `[repo.stages] before_pr_published` checks.
    checks: Vec<StageCheck>,
    /// How long the command may run.
    timeout: Duration,
    /// The newest answer of the human to a question of the task, when one was answered.
    answered_at: Option<Timestamp>,
}

impl Owner {
    /// Queues the gate of the task `request` names; `reply` is answered by the gate service when the gate is over, or at
    /// once with the refusal when the gate cannot be queued.
    pub(super) fn gate_request(&mut self, request: GateRequest, reply: oneshot::Sender<Result<Reply, Failure>>) {
        let task = request.task;
        let planned = match self.plan_gate(&task) {
            Ok(planned) => planned,
            Err(failure) => return answer(reply, failure),
        };
        let Some(queue) = self.gate.clone() else {
            return answer(
                reply,
                Failure {
                    kind: FailureKind::Internal,
                    message: "this daemon runs without a gate service: it cannot run a gate".to_owned(),
                },
            );
        };
        let started = match Timestamp::now(&self.parts.clock) {
            Ok(started) => started,
            Err(error) => {
                return answer(
                    reply,
                    Failure {
                        kind: FailureKind::Internal,
                        message: format!("the clock gives no time for the gate: {}", error_chain(&error)),
                    },
                );
            }
        };
        let (service_reply, completed) = oneshot::channel();
        let gate_task = task.clone();
        let job = GateJob {
            hold: self.holds.get(&task).map(WatchdogHold::hold),
            cancel: self.gate_cancel(&task),
            task,
            team: planned.team,
            role: planned.role,
            worktree: planned.worktree,
            command: planned.command,
            checks: planned.checks,
            timeout: planned.timeout,
            answered_at: planned.answered_at,
            reply: service_reply,
        };
        if let Err(not_queued) = queue.enqueue(job) {
            let (job, failure) = match not_queued {
                NotQueued::Full(job) => (
                    job,
                    Failure {
                        kind: FailureKind::Refused,
                        message: format!(
                            "the gate queue is full: {QUEUE} gates are waiting for the machine's one gate at a time; ask again later"
                        ),
                    },
                ),
                NotQueued::Stopped(job) => (
                    job,
                    Failure {
                        kind: FailureKind::Internal,
                        message: "the daemon is shutting down".to_owned(),
                    },
                ),
            };
            drop(job);
            answer(reply, failure);
        } else {
            self.track_gate_answer(gate_task, started, completed, reply, GateOrigin::Requested);
        }
    }

    /// Queues a gate of `task` that nobody asked for: the harness runs it for a lead that is done and whose branch has no
    /// gate at its tip. The gate is recorded as any other; the answer comes on the returned end when it is over.
    ///
    /// # Errors
    /// The refusal, when the gate cannot be queued: no gate service, a full queue, a task or a repository that is gone.
    pub(super) fn own_gate(&mut self, task: &TaskId) -> Result<oneshot::Receiver<Result<Reply, Failure>>, Failure> {
        let planned = self.plan_gate(task)?;
        let started = Timestamp::now(&self.parts.clock).map_err(|error| Failure {
            kind: FailureKind::Internal,
            message: format!("the clock gives no time for the gate: {}", error_chain(&error)),
        })?;
        let queue = self.gate.clone().ok_or_else(|| Failure {
            kind: FailureKind::Internal,
            message: "this daemon runs without a gate service: it cannot run a gate".to_owned(),
        })?;
        let (reply, answer) = oneshot::channel();
        let (service_reply, completed) = oneshot::channel();
        let job = GateJob {
            // The lead waits: no run of it is going that the watchdog could take for hung.
            hold: None,
            cancel: self.gate_cancel(task),
            task: task.clone(),
            team: planned.team,
            role: planned.role,
            worktree: planned.worktree,
            command: planned.command,
            checks: planned.checks,
            timeout: planned.timeout,
            answered_at: planned.answered_at,
            reply: service_reply,
        };
        queue.enqueue_merge(job).map_err(|not_queued| match not_queued {
            NotQueued::Full(_) => Failure {
                kind: FailureKind::Refused,
                message: format!("the gate queue is full: {QUEUE} gates are waiting"),
            },
            NotQueued::Stopped(_) => Failure {
                kind: FailureKind::Internal,
                message: "the daemon is shutting down".to_owned(),
            },
        })?;
        self.track_gate_answer(task.clone(), started, completed, reply, GateOrigin::Own);
        Ok(answer)
    }

    /// Forwards the result while retaining an owner that removal can join.
    fn track_gate_answer(
        &mut self,
        task: TaskId,
        started: Timestamp,
        completed: oneshot::Receiver<Result<Reply, Failure>>,
        reply: oneshot::Sender<Result<Reply, Failure>>,
        origin: GateOrigin,
    ) {
        let (outcome_tx, outcome_rx) = match origin {
            GateOrigin::Requested => {
                let (tx, rx) = oneshot::channel();
                (Some(tx), Some(rx))
            }
            GateOrigin::Own => (None, None),
        };
        let handle = self.gate_answers.spawn(async move {
            let result = match completed.await {
                Ok(result) => result,
                Err(error) => Err(Failure {
                    kind: FailureKind::Internal,
                    message: format!("the gate service ended without an answer: {error}"),
                }),
            };
            let gate_result = match &result {
                Ok(Reply::GateRecorded { record }) => Some(record.result.clone()),
                Ok(_) | Err(_) => None,
            };
            if reply.send(result).is_err() {
                // A disconnected client still leaves a completed gate for the owner to join.
                tracing::debug!(
                    event = agent_core::log::LogEvent::PeerGone.as_str(),
                    "the connection of a gate closed before the answer"
                );
            }
            if let Some(outcome_tx) = outcome_tx
                && outcome_tx.send(gate_result).is_err()
            {
                // The owner dropped the receiver (e.g. during shutdown or removal); nobody waits for this wake-up.
                tracing::debug!(
                    event = agent_core::log::LogEvent::PeerGone.as_str(),
                    "the owner stopped waiting for a gate answer's result"
                );
            }
        });
        self.shift_tracking
            .gate_spans
            .entry(task.clone())
            .or_default()
            .push(HumanWait {
                asked_at: started,
                answered_at: None,
            });
        self.shift_tracking.gate_answer_tasks.insert(handle.id(), task);
        if let Some(outcome_rx) = outcome_rx {
            self.shift_tracking.gate_answer_results.insert(handle.id(), outcome_rx);
        }
    }

    /// Records that the gate service has released a task's files, and wakes the task when a gate it asked for ended
    /// after its run and needs action.
    pub(super) fn gate_answer_done(
        &mut self,
        joined: Result<(tokio::task::Id, ()), tokio::task::JoinError>,
    ) -> Result<(), OwnerError> {
        let (id, ()) = joined.map_err(OwnerError::GateAnswer)?;
        let outcome_rx = self.shift_tracking.gate_answer_results.remove(&id);
        // An answer the owner does not track has no task whose span could end: it is not an error.
        let Some(task) = self.shift_tracking.gate_answer_tasks.remove(&id) else {
            return Ok(());
        };
        let now = Timestamp::now(&self.parts.clock)?;
        if let Some(open) = self
            .shift_tracking
            .gate_spans
            .get_mut(&task)
            .and_then(|spans| spans.iter_mut().rev().find(|span| span.answered_at.is_none()))
        {
            open.answered_at = Some(now);
        }
        if let Some(mut outcome_rx) = outcome_rx {
            match outcome_rx.try_recv() {
                Ok(Some(gate)) => self.wake_after_gate(&task, &gate)?,
                Ok(None) => {}
                Err(error) => {
                    tracing::debug!(
                        event = agent_core::log::LogEvent::PeerGone.as_str(),
                        task = %task,
                        error = %error,
                        "a finished gate answer task delivered no result"
                    );
                }
            }
        }
        Ok(())
    }

    /// Tells whether a finished gate of `task` may wake its agent: a team member or coordinator that is not cancelled,
    /// has no open question, and is not running, asking, stopped or paused. Checked when a gate ends and again when a
    /// gate triage answers, because the bus answer can arrive after the member changed.
    pub(super) fn gate_wake_wanted(&self, task: &TaskId) -> bool {
        let Some(found) = self.parts.state.find_task(task) else {
            return false;
        };
        match found.role {
            Role::Coordinator | Role::Member => {}
            Role::Solo | Role::Worker | Role::Reviewer | Role::Investigator | Role::Security => return false,
        }
        if self.cancels.contains_key(task) || found.member.open_question().is_some() {
            return false;
        }
        match found.member.status() {
            TaskStatus::Running | TaskStatus::Questions | TaskStatus::Stopped | TaskStatus::Paused => false,
            TaskStatus::Queued | TaskStatus::Waiting | TaskStatus::Failed | TaskStatus::Done => true,
        }
    }

    /// Queues a chat to wake `task` with `gate` when it is a team member or coordinator that needs to act on the
    /// finished gate.
    fn wake_after_gate(&mut self, task: &TaskId, gate: &GateResult) -> Result<(), OwnerError> {
        if !self.gate_wake_wanted(task) {
            return Ok(());
        }
        let Some(found) = self.parts.state.find_task(task) else {
            return Ok(());
        };
        let outcome_word = match gate.outcome {
            GateOutcome::Passed => {
                let ended_sleeping = matches!(
                    found.member.runs().last().map(Run::state),
                    Some(RunState::Ended {
                        end: RunEnd::Reported {
                            outcome: RunOutcome::Sleeping,
                        },
                        ..
                    })
                );
                if !ended_sleeping {
                    return Ok(());
                }
                "passed"
            }
            GateOutcome::Failed { .. } | GateOutcome::TimedOut | GateOutcome::TestCensusMismatch { .. } => "failed",
        };
        let team = found.team.id().clone();
        let to = found.member.agent().agent_name();
        let end = match gate.outcome {
            GateOutcome::Passed => GateEnd::Passed,
            GateOutcome::Failed { .. } | GateOutcome::TimedOut | GateOutcome::TestCensusMismatch { .. } => {
                GateEnd::Failed
            }
        };
        // The triage belongs to the repository the gate belongs to: its rules file decides it.
        let setting = if self.worker_settings_of(&team).gate_triage() {
            TriageSetting::On
        } else {
            TriageSetting::Off
        };
        let pool = if self.parts.settings.config.worker_agents().is_empty() {
            WorkerPool::Empty
        } else {
            WorkerPool::Configured
        };
        if text_for(end, setting, pool) == GateWakeText::Triage {
            let repo = found.team.repo().clone();
            let member = triage::TriageMember {
                task: task.clone(),
                team,
                to,
                head: gate.head.as_str().to_owned(),
                log: gate.log.as_path().display().to_string(),
            };
            return self.start_gate_triage(member, &repo, gate);
        }
        let text = self.parts.team_texts.render(
            TeamPrompt::GateEndedAfterRun,
            &Variables::new()
                .with("outcome", outcome_word)?
                .with("head", gate.head.as_str())?
                .with("log", gate.log.as_path().display().to_string())?,
        )?;
        self.outbox.push_back(Outbound {
            team: team.clone(),
            job: BusJob::Chat { to, text },
        });
        self.look_at(&team);
        Ok(())
    }

    /// The team, the worktree and the repository's gate of `task`.
    fn plan_gate(&self, task: &TaskId) -> Result<Planned, Failure> {
        let found = self
            .parts
            .state
            .find_task(task)
            .ok_or_else(|| not_found(format!("there is no task {task}")))?;
        let repo = found.team.repo();
        let configured = self.parts.settings.config_for(repo).repo(repo).ok_or_else(|| Failure {
            kind: FailureKind::Refused,
            message: format!("the repository {repo} of task {task} is not in agents.toml: there is no gate to run"),
        })?;
        let path = self.parts.store.home().worktree_dir(repo, task);
        let text = path.to_str().ok_or_else(|| Failure {
            kind: FailureKind::Internal,
            message: format!("the worktree {} of task {task} is not UTF-8 text", path.display()),
        })?;
        let worktree = AbsolutePath::from_str(text).map_err(|source| Failure {
            kind: FailureKind::Internal,
            message: format!(
                "the worktree of task {task} is not a valid path: {}",
                error_chain(&source)
            ),
        })?;
        let answered_at = found
            .member
            .questions()
            .iter()
            .filter_map(|question| match question.state() {
                QuestionState::Answered { at, .. } => Some(*at),
                QuestionState::Open => None,
            })
            .max();
        Ok(Planned {
            team: found.team.id().clone(),
            role: found.role,
            worktree,
            command: configured.gate.clone(),
            checks: configured.stages().checks(StageName::BeforePrPublished).to_vec(),
            timeout: configured.gate_timeout_minutes.as_duration(),
            answered_at,
        })
    }

    /// What stops the gate of `task`: a token the task owns, whether or not it has a run going — a gate outlives the run
    /// that asked for it, and the run's own token goes with the run. The human's stop or pause of the task cancels it
    /// (`stop_gates`), and the shutdown of the daemon cancels all of them.
    pub(super) fn gate_cancel(&mut self, task: &TaskId) -> CancellationToken {
        self.gate_stops
            .entry(task.clone())
            .or_insert_with(|| self.shutdown.child_token())
            .clone()
    }

    /// Stops the gates of `task`, whatever run asked for them.
    pub(super) fn stop_gates(&mut self, task: &TaskId) {
        if let Some(cancel) = self.gate_stops.remove(task) {
            cancel.cancel();
        }
    }
}

/// Answers the client of a gate with `failure`.
fn answer(reply: oneshot::Sender<Result<Reply, Failure>>, failure: Failure) {
    tracing::warn!(
        event = agent_core::log::LogEvent::RequestRefused.as_str(),
        kind = ?failure.kind,
        reason = %failure.message,
        "a client request was refused"
    );
    if reply.send(Err(failure)).is_err() {
        // The connection closed while its request waited: nobody is left to answer.
        tracing::debug!(
            event = agent_core::log::LogEvent::PeerGone.as_str(),
            "the connection of a gate closed before the answer"
        );
    }
}

pub(super) mod triage;

#[cfg(test)]
mod tests;
