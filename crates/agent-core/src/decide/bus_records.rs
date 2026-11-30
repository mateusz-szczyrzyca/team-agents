//! Exact two-member trades needed to align bus task bindings with the daemon.
use crate::ids::{AgentName, TaskId};
use std::collections::BTreeMap;

/// Returns crossed pairs once, smaller name first, sorted by name.
#[must_use]
pub fn trades(daemon: &BTreeMap<AgentName, TaskId>, bus: &BTreeMap<AgentName, TaskId>) -> Vec<(AgentName, AgentName)> {
    let holders: BTreeMap<_, _> = daemon.iter().map(|(name, task)| (task, name)).collect();
    daemon
        .iter()
        .filter_map(|(a, task_a)| {
            let task_b = bus.get(a)?;
            let b = *holders.get(task_b)?;
            (a < b && bus.get(b) == Some(task_a)).then(|| (a.clone(), b.clone()))
        })
        .collect()
}

#[cfg(test)]
mod tests;
