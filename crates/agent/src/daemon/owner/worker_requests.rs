//! Owner-side answer of `worker_requests`: reads a task's requests for workers out of the bus, outside any
//! sandbox and outside the owner loop.
//!
//! The commit guard of a sandboxed run cannot open the bus's files itself, so it asks through the control socket; a
//! run's credential authorizes it for its own task only, as for a gate. The lookup is a job: the `agentbus`
//! subprocess runs while the owner loop stays ready for other tasks' stop, status and gate traffic, and the waiters
//! for the same task are coalesced onto a lookup that is already running.

use agent_core::ids::TaskId;
use agent_core::protocol::{Command, Failure, FailureKind, Reply};
use agent_runtime::agentbus::AgentBus;
use agent_runtime::history::Scoped;
use agent_runtime::process::error_chain;
use tokio::sync::oneshot;

use super::Owner;

impl Owner {
    /// Dispatches the commands whose answers are given by jobs of the owner instead of its state: a gate runs
    /// through the gate service, a resource run through its job, and a worker request through its lookup. The rest
    /// comes back to the caller.
    ///
    /// A worker request is answered out of the owner loop: its lookup runs as a job so a busy or contended bus
    /// cannot keep stop, status and gate traffic waiting.
    pub(super) fn job_command(
        &mut self,
        command: Command,
        reply: oneshot::Sender<Result<Reply, Failure>>,
    ) -> Option<(Command, oneshot::Sender<Result<Reply, Failure>>)> {
        match command {
            // A gate is answered when it has run, by the service: the reply goes with the job.
            Command::Gate(request) => {
                self.gate_request(request, reply);
                None
            }
            Command::ResourceRun(request) => {
                self.resource_run_request(request, reply);
                None
            }
            Command::WorkerRequests(request) => {
                self.worker_requests_request(&request.task, reply);
                None
            }
            other => Some((other, reply)),
        }
    }

    /// Queues the run's ask and answers `reply` when its lookup is over.
    ///
    /// The facts are read by one [`AgentBus::helper_dump`] per task at a time: a lookup already running serves the
    /// new asker with the same result, so a run that asks twice in a row runs the subprocess once.
    pub(super) fn worker_requests_request(&mut self, task: &TaskId, reply: oneshot::Sender<Result<Reply, Failure>>) {
        if let Some(waiters) = self.worker_request_waiters.get_mut(task) {
            waiters.push(reply);
            return;
        }
        self.worker_request_waiters.insert(task.clone(), vec![reply]);
        let lookup = worker_request_lookup(self.parts.bus.clone(), task.clone());
        let dispatch = tracing::dispatcher::get_default(Clone::clone);
        let _tracked = self.worker_requests_lookups.spawn(Scoped::new(lookup, dispatch));
    }

    /// Runs `lookup` as a job of the owner's lookups, tracked so the owner can tell which task's answer a job ends
    /// without, even when it panics.
    pub(super) fn track_lookup(
        &mut self,
        _task: TaskId,
        lookup: impl std::future::Future<Output = (TaskId, Result<Reply, Failure>)> + Send + 'static,
    ) {
        let dispatch = tracing::dispatcher::get_default(Clone::clone);
        let _tracked = self.worker_requests_lookups.spawn(Scoped::new(lookup, dispatch));
    }

    /// Serves the waiters of a lookup that is over.
    ///
    /// A lookup without an answer (the daemon was ending, or its task ended wrong) leaves its askers to the
    /// client's own request timeout, as a connection lost mid-request does; everything else answers with the
    /// lookup's answer once, including the askers that coalesced onto it.
    pub(super) fn worker_request_lookup_done(
        &mut self,
        joined: Result<(tokio::task::Id, (TaskId, Result<Reply, Failure>)), tokio::task::JoinError>,
    ) {
        let (task, result) = match joined {
            Ok((_, pair)) => pair,
            Err(joined) => {
                // Silence is carried by the askers' own request timeout: the client falls back to the bus, exactly
                // as it does for a daemon that went away mid-request. A lookup that panicked is a bug; it is logged.
                if !joined.is_cancelled() {
                    tracing::error!(%joined, "the worker requests lookup ended without an answer");
                }
                return;
            }
        };
        let Some(waiters) = self.worker_request_waiters.remove(&task) else {
            // The waiters were already answered by the shutdown sweep; the subprocess's work is served to nobody.
            return;
        };
        match result {
            Ok(reply) => {
                for waiter in waiters {
                    answer(waiter, Ok(reply.clone()));
                }
            }
            Err(failure) => {
                tracing::warn!(
                    event = agent_core::log::LogEvent::RequestRefused.as_str(),
                    kind = ?failure.kind,
                    reason = %failure.message,
                    task = %task,
                    "a worker request was refused"
                );
                for waiter in waiters {
                    answer(waiter, Err(failure.clone()));
                }
            }
        }
    }

    /// Answers the askers whose lookup is aborted by the daemon's end: the same refusal a queue refuses with.
    pub(super) fn shutdown_worker_requests(&mut self) {
        let dones = std::mem::take(&mut self.worker_request_waiters);
        for waiters in dones.into_values() {
            for waiter in waiters {
                answer(
                    waiter,
                    Err(Failure {
                        kind: FailureKind::Internal,
                        message: "the daemon is shutting down; ask the worker requests again when it is up".to_owned(),
                    }),
                );
            }
        }
    }
}

/// Reads the requests for workers of `task` from the bus.
///
/// # Errors
/// The bus's failure when the subprocess is refused or times out; the asking guard hands it to its fallback.
async fn worker_request_lookup(bus: AgentBus, task: TaskId) -> (TaskId, Result<Reply, Failure>) {
    let result = match bus.helper_dump(&task).await {
        Ok(requests) => Ok(Reply::WorkerRequests {
            requests: requests.iter().map(super::worker_steps::request_fact).collect(),
        }),
        Err(error) => Err(Failure {
            kind: FailureKind::Internal,
            message: format!(
                "the requests for workers of {task} cannot be read from the bus: {}",
                error_chain(&error)
            ),
        }),
    };
    (task, result)
}

/// Sends an answer to one ask of the commands, or notes the asker's connection that closed first.
fn answer(reply: oneshot::Sender<Result<Reply, Failure>>, result: Result<Reply, Failure>) {
    if reply.send(result).is_err() {
        // The request's connection closed while its lookup ran: nobody is left to answer.
        tracing::debug!(
            event = agent_core::log::LogEvent::PeerGone.as_str(),
            "the asker of the worker requests closed before its lookup ended"
        );
    }
}
