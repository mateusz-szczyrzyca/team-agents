//! Owner-side answer of `worker_requests`: reads a task's requests for workers straight from the bus, outside any
//! sandbox.
//!
//! The commit guard of a sandboxed run cannot open the bus's files itself, so it asks through the control socket; a
//! run's credential authorizes it for its own task only, as for a gate.

use agent_core::protocol::{Failure, FailureKind, Reply, WorkerRequestsRequest};
use agent_runtime::process::error_chain;

use super::Owner;

impl Owner {
    /// Answers with the requests for workers that runs of `request.task` made, oldest first.
    ///
    /// The answer is given at once: the bus is read here and now, and it does not depend on how long a run of the
    /// underlying task lasts.
    ///
    /// # Errors
    /// [`FailureKind::Internal`] when the bus cannot be read; the caveat says so, and the asking guard reads its own
    /// fallback. For a run the authorization has allowed only its own task; asking for another is refused before
    /// this is reached. A name that cannot be a key of the state never gets here; nothing is looked up in it.
    pub(super) async fn worker_requests(&self, request: WorkerRequestsRequest) -> Result<Reply, Failure> {
        let requests = match self.parts.bus.helper_dump(&request.task).await {
            Ok(requests) => requests,
            Err(error) => {
                return Err(Failure {
                    kind: FailureKind::Internal,
                    message: format!(
                        "the requests for workers of {} cannot be read from the bus: {}",
                        request.task,
                        error_chain(&error)
                    ),
                });
            }
        };
        Ok(Reply::WorkerRequests {
            requests: requests.iter().map(super::worker_steps::request_fact).collect(),
        })
    }
}
