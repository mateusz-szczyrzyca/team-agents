//! The daemon's room is independent of every team bus and run queue.
use super::{Client, DecidedBy, Failure, FailureKind, Owner, OwnerError, Reply};
use agent_core::protocol::RoomRequest;

impl Owner {
    pub(super) async fn room_request(
        &mut self,
        _client: &Client,
        _request: RoomRequest,
        _by: DecidedBy,
    ) -> Result<Result<Reply, Failure>, OwnerError> {
        Ok(Err(Failure {
            kind: FailureKind::Refused,
            message: "no turn is open".into(),
        }))
    }
}
#[cfg(test)]
mod tests;
