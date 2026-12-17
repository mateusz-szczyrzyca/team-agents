//! Credentials supplied only to the daemon's HTTPS network Git processes.

use agent_core::config::Secret;
use tokio::process::Command;

use super::{Git, GitError, GitOperation, REMOTE, Reach, arg, whole_text};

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

    /// Applies credentials after resolving the network operation's effective remote.
    pub(super) async fn network_environment(
        &self,
        operation: GitOperation,
        reach: Reach,
        process: &mut Command,
    ) -> Result<(), GitError> {
        let Some(token) = self.github_token.as_ref().filter(|_| reach == Reach::Network) else {
            return Ok(());
        };
        // get-url expands insteadOf/pushInsteadOf and respects pushurl. Never hand a credential to
        // a local inspection process or change authentication for an SSH or filesystem remote.
        let mut args = vec![arg("remote"), arg("get-url")];
        if operation == GitOperation::Push {
            args.push(arg("--push"));
        }
        args.push(arg(REMOTE));
        let captured = self.run_ok(GitOperation::OriginUrl, Reach::Local, &args).await?;
        let remote = whole_text(GitOperation::OriginUrl, &captured.stdout, self.limits)?;
        if remote.trim_end().starts_with("https://") {
            // Reset the helper list before adding ours, including URL-specific helpers. Parameters
            // otherwise override COUNT and could reintroduce a user login or the Podman helper.
            process
                .env_remove("GIT_CONFIG_PARAMETERS")
                .env("GIT_CONFIG_COUNT", "2")
                .env("GIT_CONFIG_KEY_0", "credential.helper")
                .env("GIT_CONFIG_VALUE_0", "")
                .env("GIT_CONFIG_KEY_1", "credential.helper")
                .env("GIT_CONFIG_VALUE_1", HELPER)
                .env("AGENT_GIT_TOKEN", token.expose());
        }
        Ok(())
    }
}
