//! Independent filesystem grants for a Codex reader run.

use super::{
    AGENTS_HOME_READABLE_ENTRIES, AgentSandboxConfig, PathList, RunEnvironment, SafetyFilter, SandboxRules,
    SandboxScope, TERMINAL_DEVICES, TaskPlaces, add_cli_dirs,
};
use crate::config::AbsolutePath;
use std::path::Path;

/// Canonical files and system roots with distinct reader grant purposes.
#[derive(Debug)]
pub struct ReaderPlaces {
    /// Program files that may be read and executed.
    pub programs: Vec<AbsolutePath>,
    /// Library and system paths that may only be read.
    pub readable: Vec<AbsolutePath>,
}

/// Builds independent reader rules from named program and system grants.
#[must_use]
pub fn reader_rules_for_places(
    task: &TaskPlaces,
    agent: &AgentSandboxConfig,
    env: &RunEnvironment,
    places: ReaderPlaces,
) -> SandboxRules {
    reader_rules(task, agent, env, places.programs, places.readable)
}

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
    let mut writable = PathList::default();
    add_cli_dirs(&mut writable, agent, &SafetyFilter::new(task, env), env.home.as_path());
    let mut no_remove = PathList::default();
    no_remove.push_trusted(task.task_dir.as_path());
    for device in TERMINAL_DEVICES {
        no_remove.push_trusted(Path::new(device));
    }
    let mut reads = PathList::default();
    let filter = SafetyFilter::new(task, env);
    for path in readable {
        if filter.allows_general(path.as_path()) {
            reads.push_trusted(path.as_path());
        }
    }
    for path in programs
        .iter()
        .chain(task.worktree.iter())
        .chain(task.git_common_dir.iter())
        .chain(task.git_worktree_dir.iter())
    {
        reads.push_trusted(path.as_path());
    }
    for entry in AGENTS_HOME_READABLE_ENTRIES {
        reads.push_trusted(&env.agents_home.as_path().join(entry));
    }
    SandboxRules {
        version: 2,
        writable: writable.into_vec(),
        writable_no_remove: no_remove.into_vec(),
        readable: Some(reads.into_vec()),
        executable: Some(programs),
        scopes: vec![
            SandboxScope::Signals,
            SandboxScope::AbstractSockets,
            SandboxScope::UnixPaths,
        ],
        connectable: Vec::new(),
        teammate_readable: Vec::new(),
    }
}

#[cfg(test)]
#[path = "reader_tests.rs"]
mod tests;
