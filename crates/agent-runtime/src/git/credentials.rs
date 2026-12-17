//! Daemon credentials in network Git environments, with a helper scoped to HTTPS github.com.

use agent_core::config::Secret;
use tokio::process::Command;

use super::{Git, Reach};

#[cfg(test)]
mod tests;

/// Git supplies the action as the first argument; storing credentials is deliberately a no-op.
/// The shell receives the token through its environment, never through an argument or configuration value.
const HELPER: &str = "!f() { if test \"$1\" = get; then printf '%s\\n' 'username=x-access-token' \"password=$AGENT_GIT_TOKEN\"; fi; }; f";

impl Git {
    /// Supplies a daemon credential to network Git environments and the HTTPS github.com helper.
    #[must_use]
    pub fn with_github_token(mut self, token: Option<Secret>) -> Self {
        self.github_token = token;
        self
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
