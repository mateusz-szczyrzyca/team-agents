//! Exact two-member trades needed to align bus task bindings with the daemon.
use crate::ids::{AgentName, TaskId};
use std::collections::BTreeMap;

/// Returns crossed pairs once, smaller name first, sorted by name.
#[must_use]
pub fn trades(
    _daemon: &BTreeMap<AgentName, TaskId>,
    _bus: &BTreeMap<AgentName, TaskId>,
) -> Vec<(AgentName, AgentName)> {
    Vec::new()
}

#[cfg(test)]
mod tests;
