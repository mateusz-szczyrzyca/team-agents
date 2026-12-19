//! The verdict of a security checker's run: what its report decides for the approved item.

use agent_core::ids::TaskId;

use super::super::super::{Located, Owner, OwnerError};

impl Owner {
    /// Takes the final message of the security checker `task` whose run ended with `STATUS: DONE`.
    ///
    /// # Errors
    /// [`OwnerError`] when the state or a file of the home cannot be written.
    pub(in crate::daemon::owner) async fn security_ended(
        &mut self,
        _task: &TaskId,
        _located: &Located,
        _message: Option<&str>,
    ) -> Result<(), OwnerError> {
        Ok(())
    }
}
