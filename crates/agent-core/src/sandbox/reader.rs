//! Independent filesystem grants for a Codex reader run.

use super::{AgentSandboxConfig, RunEnvironment, SandboxRules, TaskPlaces};
use crate::config::AbsolutePath;

/// Builds reader rules from canonical executable files and prefiltered readable library/system places.
/// The caller must reject canonical writable overlaps and exclude program folders from `readable`.
#[must_use]
pub fn reader_rules(
    task: &TaskPlaces,
    agent: &AgentSandboxConfig,
    env: &RunEnvironment,
    programs: Vec<AbsolutePath>,
    readable: Vec<AbsolutePath>,
) -> SandboxRules {
    let _inputs = (task, agent, env);
    SandboxRules {
        version: 2,
        writable: Vec::new(),
        writable_no_remove: Vec::new(),
        readable: Some(readable),
        executable: Some(programs),
        scopes: Vec::new(),
        connectable: Vec::new(),
        teammate_readable: Vec::new(),
    }
}

#[cfg(test)]
#[path = "reader_tests.rs"]
mod tests;
