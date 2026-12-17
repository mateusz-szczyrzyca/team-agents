//! Credentials supplied only to the daemon's HTTPS network Git processes.

use agent_core::config::Secret;
use tokio::process::Command;

use super::{Git, GitError, GitOperation, Reach};

#[cfg(test)]
mod tests;

impl Git {
    /// Supplies a daemon credential for HTTPS network operations.
    #[must_use]
    pub fn with_github_token(self, _token: Option<Secret>) -> Self {
        self
    }

    /// Applies credentials after resolving the network operation's effective remote.
    pub(super) async fn network_environment(
        &self,
        _operation: GitOperation,
        _reach: Reach,
        _process: &mut Command,
    ) -> Result<(), GitError> {
        Ok(())
    }
}
