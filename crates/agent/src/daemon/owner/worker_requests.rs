//! Owner-side answer of `worker_requests`: reads a task's requests for workers straight from the bus, outside any
//! sandbox.
//!
//! The commit guard of a sandboxed run cannot open the bus's files itself, so it asks through the control socket; a
//! run's credential authorizes it for its own task only, as for a gate.

use agent_core::protocol::{Failure, FailureKind, Reply, WorkerRequestsRequest};
use agent_runtime::process::error_chain;
use tokio::sync::oneshot;

use super::{Owner, deliver_answer};

impl Owner {
    /// Answers with the requests for workers that runs of `request.task` made, oldest first.
    ///
    /// The answer is given at once: the bus is read here and now, and it does not depend on how long a run of the
    /// underlying task lasts. When the bus cannot be read, the client is told the operation failed; the guard keeps
    /// working from its fallback, because a refusal alone would stop no commit that another check allows.
    pub(super) async fn worker_requests(
        &self,
        request: WorkerRequestsRequest,
        reply: oneshot::Sender<Result<Reply, Failure>>,
    ) {
        let requests = match self.parts.bus.helper_dump(&request.task).await {
            Ok(requests) => requests,
            Err(error) => {
                deliver_answer(
                    reply,
                    Err(Failure {
                        kind: FailureKind::Internal,
                        message: format!(
                            "the requests for workers of {} cannot be read from the bus: {}",
                            request.task,
                            error_chain(&error)
                        ),
                    }),
                );
                return;
            }
        };
        let facts = requests.iter().map(super::worker_steps::request_fact).collect();
        deliver_answer(reply, Ok(Reply::WorkerRequests { requests: facts }));
    }
}
