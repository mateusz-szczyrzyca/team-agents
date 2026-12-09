//! The `sandbox:` line of `agent status <task>`, showing which Landlock protections hold for a sandboxed task.

use std::fs;
use std::io;

use agent_core::ids::TaskId;
use agent_runtime::process::error_chain;
use agent_runtime::store::Home;

#[cfg(test)]
mod tests;

/// The `sandbox:` line for `task`, read from `tasks/<task>/sandbox-status`; empty when the task has no sandbox
/// status file (e.g. `sandbox = "off"`).
#[must_use]
pub(crate) fn line(home: &Home, task: &TaskId) -> String {
    let path = home.sandbox_status_file(task);
    match fs::read_to_string(&path) {
        Ok(text) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                String::new()
            } else {
                format!("{trimmed}\n")
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
        Err(error) => format!("sandbox: cannot be read ({})\n", error_chain(&error)),
    }
}
