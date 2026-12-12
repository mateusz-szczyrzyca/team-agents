//! The owner's side of `gate`: the task, the repository's gate and the run of the task are looked up and the gate is
//! put on the queue of the gate service, which answers the client when it has run.
//!
//! The owner never waits for a gate: the reply of the client goes with the job. While the gate waits and runs, the
//! task's run is held off the watchdog, and stopping or pausing the task stops its gate, even when the run that asked
//! for it has ended.

use std::str::FromStr;
use std::time::Duration;

use agent_core::config::{AbsolutePath, CommandLine};
use agent_core::decide::round_limit::HumanWait;
use agent_core::ids::{TaskId, TeamId};
use agent_core::protocol::{Failure, FailureKind, GateRequest, Reply};
use agent_core::state::{QuestionState, Timestamp};
use agent_runtime::process::error_chain;
use agent_runtime::run::WatchdogHold;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use super::{Owner, OwnerError, not_found};
use crate::daemon::gate::{GateJob, NotQueued, QUEUE};

/// What the owner finds out about the gate of a task before it queues it.
struct Planned {
    /// The task's team.
    team: TeamId,
    /// The task's worktree.
    worktree: AbsolutePath,
    /// The repository's gate command.
    command: CommandLine,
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
            worktree: planned.worktree,
            command: planned.command,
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
            self.track_gate_answer(gate_task, started, completed, reply);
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
            worktree: planned.worktree,
            command: planned.command,
            timeout: planned.timeout,
            answered_at: planned.answered_at,
            reply: service_reply,
        };
        queue.enqueue(job).map_err(|not_queued| match not_queued {
            NotQueued::Full(_) => Failure {
                kind: FailureKind::Refused,
                message: format!("the gate queue is full: {QUEUE} gates are waiting"),
            },
            NotQueued::Stopped(_) => Failure {
                kind: FailureKind::Internal,
                message: "the daemon is shutting down".to_owned(),
            },
        })?;
        self.track_gate_answer(task.clone(), started, completed, reply);
        Ok(answer)
    }

    /// Forwards the result while retaining an owner that removal can join.
    fn track_gate_answer(
        &mut self,
        task: TaskId,
        started: Timestamp,
        completed: oneshot::Receiver<Result<Reply, Failure>>,
        reply: oneshot::Sender<Result<Reply, Failure>>,
    ) {
        let handle = self.gate_answers.spawn(async move {
            let result = match completed.await {
                Ok(result) => result,
                Err(error) => Err(Failure {
                    kind: FailureKind::Internal,
                    message: format!("the gate service ended without an answer: {error}"),
                }),
            };
            if reply.send(result).is_err() {
                // A disconnected client still leaves a completed gate for the owner to join.
                tracing::debug!(
                    event = agent_core::log::LogEvent::PeerGone.as_str(),
                    "the connection of a gate closed before the answer"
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
    }

    /// Records that the gate service has released a task's files.
    pub(super) fn gate_answer_done(
        &mut self,
        joined: Result<(tokio::task::Id, ()), tokio::task::JoinError>,
    ) -> Result<(), OwnerError> {
        let (id, ()) = joined.map_err(OwnerError::GateAnswer)?;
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
        let configured = self.parts.settings.config.repo(repo).ok_or_else(|| Failure {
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
            worktree,
            command: configured.gate.clone(),
            timeout: configured.gate_timeout_minutes.as_duration(),
            answered_at,
        })
    }

    /// What stops the gate of `task`: a token the task owns, whether or not it has a run going — a gate outlives the run
    /// that asked for it, and the run's own token goes with the run. The human's stop or pause of the task cancels it
    /// (`stop_gates`), and the shutdown of the daemon cancels all of them.
    fn gate_cancel(&mut self, task: &TaskId) -> CancellationToken {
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

#[cfg(test)]
mod tests;
