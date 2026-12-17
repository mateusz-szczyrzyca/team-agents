//! Pure credential changes shared by agent runs and command checks.

use super::{RunError, add_git_config};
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
pub(super) fn environment(_access: AgentAccess, _secrets: &Secrets, _task_dir: &Path) -> Result<Environment, RunError> {
    Ok(Environment::default())
}

impl Environment {
    /// Applies changes after secrets, preserving git identity entries.
    pub(super) fn apply(&self, env: &mut BTreeMap<EnvName, String>) -> Result<(), RunError> {
        env.extend(self.set.clone());
        for (key, value) in &self.git {
            add_git_config(env, key, value)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
