//! Pure credential changes shared by agent runs and command checks.

use super::{RunError, add_git_config, env_name, utf8};
use agent_core::config::{AgentAccess, EnvName, Secrets};
use std::collections::BTreeMap;
use std::path::Path;

/// Variables and git settings to add, and inherited variables to remove.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Environment {
    /// Values that replace the agent and account environment.
    pub(super) set: BTreeMap<EnvName, String>,
    /// Variables removed at spawn, including inherited daemon values.
    pub(super) remove: Vec<EnvName>,
    /// Git configuration applied after the identity slots.
    pub(super) git: Vec<(&'static str, String)>,
}

/// Computes credential changes without reading the filesystem or process environment.
pub(super) fn environment(access: AgentAccess, secrets: &Secrets, task_dir: &Path) -> Result<Environment, RunError> {
    if access == AgentAccess::Inherit {
        return Ok(Environment::default());
    }
    let mut changes = Environment {
        set: BTreeMap::from([(env_name("GH_CONFIG_DIR")?, utf8(&task_dir.join("gh-empty"))?.to_owned())]),
        remove: vec![env_name("GH_TOKEN")?, env_name("GITHUB_TOKEN")?],
        git: vec![("credential.helper", String::new())],
    };
    if access == AgentAccess::Read {
        let token = secrets
            .github_read_token()
            .ok_or(agent_core::config::GithubAccessError)?;
        for name in &changes.remove {
            changes.set.insert(name.clone(), token.expose().to_owned());
        }
        // Git invokes this shell function with get/store/erase; only get returns credentials.
        // The token is read from the child's environment and never appears in git's arguments.
        changes.git.push(("credential.helper", "!f() { if test \"$1\" = get; then printf '%s\\n' 'username=x-access-token' \"password=$GH_TOKEN\"; fi; }; f".to_owned()));
    }
    Ok(changes)
}

/// Clears previous logins before creating the task-local restricted gh configuration.
pub(super) async fn prepare_directory(access: AgentAccess, task_dir: &Path) -> Result<(), RunError> {
    if access != AgentAccess::Inherit {
        let path = task_dir.join("gh-empty");
        match tokio::fs::remove_dir_all(&path).await {
            Ok(()) => {}
            // A first launch has no directory yet; its desired initial state is already empty.
            Err(source) if source.kind() == std::io::ErrorKind::NotFound => {}
            Err(source) => return Err(RunError::LayDown { path, source }),
        }
        tokio::fs::create_dir_all(&path)
            .await
            .map_err(|source| RunError::LayDown { path, source })?;
    }
    Ok(())
}

impl Environment {
    /// Applies changes after secrets, preserving git identity entries.
    pub(super) fn apply(&self, env: &mut BTreeMap<EnvName, String>) -> Result<(), RunError> {
        for name in &self.remove {
            env.remove(name);
        }
        if !self.remove.is_empty() {
            env.insert(
                env_name(crate::process::REMOVE_ENVIRONMENT)?,
                self.remove.iter().map(EnvName::as_str).collect::<Vec<_>>().join(" "),
            );
        }
        env.extend(self.set.clone());
        for (key, value) in &self.git {
            add_git_config(env, key, value)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
