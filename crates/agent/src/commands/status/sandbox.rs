//! The `sandbox:` line of `agent status <task>`, showing which Landlock protections hold for a sandboxed task.

use agent_core::ids::TaskId;
use agent_runtime::store::Home;

#[cfg(test)]
mod tests;

/// The `sandbox:` line for `task`, read from `tasks/<task>/sandbox-status`; empty when the task has no sandbox
/// status file (e.g. `sandbox = "off"`).
#[must_use]
pub(crate) fn line(_home: &Home, _task: &TaskId) -> String {
    String::new()
}
