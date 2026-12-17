//! Credentials supplied only to the daemon's HTTPS network Git processes.

use agent_core::config::Secret;
use tokio::process::Command;

use super::{Git, GitError, GitOperation, Reach};

#[cfg(test)]
mod tests;

/// Git supplies the action as the first argument; storing credentials is deliberately a no-op.
/// The shell receives the token through its environment, never through an argument or configuration value.
const HELPER: &str = "!f() { if test \"$1\" = get; then printf '%s\\n' 'username=x-access-token' \"password=$AGENT_GIT_TOKEN\"; fi; }; f";

impl Git {
    /// Supplies a daemon credential for HTTPS network operations.
    #[must_use]
    pub fn with_github_token(mut self, token: Option<Secret>) -> Self {
        self.github_token = token;
        self
    }

    /// Lets Git match HTTPS github.com credentials without querying the remote URL.
    pub(super) fn network_environment(
        &self,
        _operation: GitOperation,
        reach: Reach,
        process: &mut Command,
    ) -> std::future::Ready<Result<(), GitError>> {
        self.configure_network_credentials(reach, process);
        std::future::ready(Ok(()))
    }

    /// Adds the host-scoped helper before the Git subcommand, with the credential only in the environment.
    pub(super) fn configure_network_credentials(&self, reach: Reach, process: &mut Command) {
        if let Some(token) = self.github_token.as_ref().filter(|_| reach == Reach::Network) {
            // Command-line configuration follows inherited configuration, including PARAMETERS.
            // The empty helper resets user/Podman helpers only for this HTTPS host. Git applies
            // URL rewrites and push URLs itself, so no additional origin lookup is needed.
            process
                .args(["-c", "credential.https://github.com.helper=", "-c"])
                .arg(format!("credential.https://github.com.helper={HELPER}"))
                .env("AGENT_GIT_TOKEN", token.expose());
        }
    }
}
