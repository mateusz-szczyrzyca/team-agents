//! The owner's judgement of open supervisor proposals at their deadlines: an unresolved one is told to the human once.
use super::{Owner, OwnerError, Timestamp};

impl Owner {
    /// Judges every open proposal at `now` and tells the human about the unresolved ones, once each.
    ///
    /// Stub of the red commit: it judges nothing yet.
    pub(in crate::daemon::owner) async fn expire_proposals(&mut self, _now: Timestamp) -> Result<(), OwnerError> {
        Ok(())
    }
}
