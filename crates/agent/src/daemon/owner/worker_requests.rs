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
use std::pin::Pin;
use tokio::sync::oneshot;

use super::Owner;

/// The most callers that may wait in line behind one task's lookup at a time: beyond it, an asker is refused at once
/// instead of a kept list growing past every asker that already went away.
const WORKER_REQUEST_WAITERS_LIMIT: usize = 8;

/// The taking in of one lookup job: its answer with the job's id, or the join that says the job ended without one —
/// by its id, the only thing a panicked job still answers with.
type LookupEnded = Result<(tokio::task::Id, (TaskId, Result<Reply, Failure>)), tokio::task::JoinError>;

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
    /// new asker with the same result, so a run that asks twice in a row runs the subprocess once. The asks that
    /// coalesce onto one lookup are bounded by [`WORKER_REQUEST_WAITERS_LIMIT`]: an asker above it is refused at
    /// once instead of a kept list growing past every asker whose connection already went away.
    fn worker_requests_request(&mut self, task: &TaskId, reply: oneshot::Sender<Result<Reply, Failure>>) {
        if let Some(waiters) = self.worker_request_waiters.get_mut(task) {
            // A caller whose connection closed while its lookup runs leaves nothing behind: pruning makes the kept
            // state proportional to the callers still asking, and frees the slots of the gone ones.
            waiters.retain(|waiter| !waiter.is_closed());
            if waiters.len() >= WORKER_REQUEST_WAITERS_LIMIT {
                answer(
                    reply,
                    Err(Failure {
                        kind: FailureKind::Conflict,
                        message: format!(
                            "the asks already waiting for {task} have reached the limit of {WORKER_REQUEST_WAITERS_LIMIT}; ask again a little later"
                        ),
                    }),
                );
                return;
            }
            waiters.push(reply);
            return;
        }
        self.worker_request_waiters.insert(task.clone(), vec![reply]);
        let lookup = worker_request_lookup(self.parts.bus.clone(), task.clone());
        self.track_lookup(task.clone(), lookup);
    }

    /// Runs `lookup` as one job of the owner's lookups, and answers its task's askers with what it brings.
    ///
    /// The job always brings its task's answer: [`Recovering`] polls the lookup in place, so a lookup that panics
    /// answers as the owner's failure about the lost answer, and no job keeps its task's askers waiting behind a
    /// lookup that will never end.
    fn track_lookup(
        &mut self,
        task: TaskId,
        lookup: impl std::future::Future<Output = (TaskId, Result<Reply, Failure>)> + Send + 'static,
    ) {
        let dispatch = tracing::dispatcher::get_default(Clone::clone);
        let _joined_by_the_owner_loop = self
            .worker_requests_lookups
            .spawn(Scoped::new(Recovering::new(lookup, task), dispatch));
    }

    /// Serves the waiters of a lookup that is over, by the id of the job the owner loop took in.
    ///
    /// Everything answers with the lookup's answer once, including the askers that coalesced onto it. A lookup that
    /// ended without its answer — a job that panicked, or one lost to the daemon's end — refused its askers and
    /// freed their task for the next ask, so no asker waits behind the job for ever and none joins it again.
    pub(super) fn worker_request_lookup_done(&mut self, joined: LookupEnded) {
        let (task, result) = match joined {
            Ok((_, pair)) => pair,
            Err(joined) => {
                // The owner's jobs, in [`Owner::worker_requests_lookups`], are the wrapped lookups of
                // [`Recovering`], which bring their task's answer even when the lookup inside breaks; an `Err`
                // here can only be the daemon's end (`abort_all` in the shutdown sweep) or the tracing job
                // itself breaking, whose waiters the sweep itself answers.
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
        // A caller whose connection went away while its lookup ran is not answered again, and its slot's answer is
        // not built for it: the work of completion is proportional to the callers still asking.
        let waiters = waiters.into_iter().filter(|waiter| !waiter.is_closed());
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

/// The job of [`Owner::track_lookup`] for one lookup: the lookup polled in place, with the panic boundary around
/// its polls.
///
/// # Panics
/// Never: a panic in the lookup's own poll is caught and turned into what the job brings home instead, the refusal
/// the owner keeps for a lost lookup, so the job's task's askers are refused at once and their task is taken out of
/// `worker_request_waiters` for the next ask, instead of waiting behind a lookup that will never end. The lookup is
/// then polled away, and every poll after the panic answers the same refusal. A panic the boundary does not catch —
/// in the tracing job itself — is a bug; the join of [`LookupEnded`] logs it. The lookup hangs from a `Pin<Box<F>>`,
/// which frees its polls of any `Unpin` bound on `F`: the box owns the one address the polls count on and moves
/// freely without moving the future inside, so the pinning needs no unsafe.
struct Recovering<F> {
    /// The lookup, pinned for its address in the job, until its poll panicked; `None` from then on.
    lookup: Option<Pin<Box<F>>>,
    /// The task the lookup reads the requests for.
    task: TaskId,
    /// What the lookup left when its poll panicked; `None` until then.
    panicked: Option<String>,
}

impl<F> Recovering<F>
where
    F: std::future::Future<Output = (TaskId, Result<Reply, Failure>)> + Send + 'static,
{
    /// Puts `lookup` and the task it answers for into one job.
    fn new(lookup: F, task: TaskId) -> Self {
        // The box is the job's own memory: the lookup's address never moves past it, and `Pin<Box<F>>` unpins
        // itself, so the polls of this job go on without the lookup having to be `Unpin`.
        Self {
            lookup: Some(Box::pin(lookup)),
            task,
            panicked: None,
        }
    }

    /// What the job brings for a lookup that ended without its own answer.
    fn lost(&self) -> Result<Reply, Failure> {
        Err(Failure {
            kind: FailureKind::Internal,
            message: format!(
                "the lookup of the requests for workers ended without its answer: {}; ask again",
                self.panicked
                    .as_deref()
                    .unwrap_or("the tracing job of the owner ended instead")
            ),
        })
    }
}

impl<F> std::future::Future for Recovering<F>
where
    F: std::future::Future<Output = (TaskId, Result<Reply, Failure>)> + Send + 'static,
{
    type Output = (TaskId, Result<Reply, Failure>);

    fn poll(mut self: Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<Self::Output> {
        let Some(lookup) = self.lookup.as_mut() else {
            // The lookup panicked and was polled away: every poll after the panic answers the lost lookup.
            return std::task::Poll::Ready((self.task.clone(), self.lost()));
        };
        // The lookup owns what it talks to (the subprocess it captured and the channel of its own ask); a panic in
        // its poll leaves that state to be dropped, nothing shared is left inconsistent. The boundary holds until
        // the lookup's task is seen again at the join of the owner loop, which answers its task's askers either way.
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| lookup.as_mut().poll(cx))) {
            Ok(poll) => poll,
            Err(payload) => {
                let why = message_of(&payload);
                self.lookup = None;
                self.panicked = Some(why.clone());
                tracing::error!(
                    event = agent_core::log::LogEvent::RequestRefused.as_str(),
                    reason = %why,
                    task = %self.task,
                    "the lookup of the requests for workers ended without its answer"
                );
                std::task::Poll::Ready((self.task.clone(), self.lost()))
            }
        }
    }
}

/// The panic payload a lookup left: most panics carry a text; the rest cannot be told apart, so they are named as
/// what they are.
fn message_of(payload: &Box<dyn std::any::Any + Send>) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|text| (*text).to_owned())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "a panic payload that is not a text".to_owned())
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

#[cfg(test)]
#[path = "worker_requests_tests.rs"]
mod tests;
