//! The `sandbox:` line of `agent status <task>`, showing which Landlock protections hold for a sandboxed task.

use std::fs;
use std::io::{self, Read as _};

use agent_core::ids::TaskId;
use agent_runtime::process::error_chain;
use agent_runtime::store::Home;

#[cfg(test)]
mod tests;

/// Maximum bytes read from `tasks/<task>/sandbox-status` when formatting `agent status <task>`.
const MAX_SANDBOX_STATUS_BYTES: usize = 4096;

/// One byte above [`MAX_SANDBOX_STATUS_BYTES`], used with [`io::Read::take`] to detect oversized files.
const MAX_SANDBOX_STATUS_READ_BYTES: u64 = 4097;

/// The `sandbox:` line for `task`, read from `tasks/<task>/sandbox-status`; empty when the task has no sandbox
/// status file (e.g. `sandbox = "off"`).
#[must_use]
pub(crate) fn line(home: &Home, task: &TaskId) -> String {
    let path = home.sandbox_status_file(task);
    let file = match fs::File::open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return String::new(),
        Err(error) => return format!("sandbox: cannot be read ({})\n", error_chain(&error)),
    };
    let mut bytes = Vec::new();
    if let Err(error) = file.take(MAX_SANDBOX_STATUS_READ_BYTES).read_to_end(&mut bytes) {
        return format!("sandbox: cannot be read ({})\n", error_chain(&error));
    }
    if bytes.len() > MAX_SANDBOX_STATUS_BYTES {
        return format!("sandbox: cannot be read (exceeds {MAX_SANDBOX_STATUS_BYTES} bytes)\n");
    }
    let text = match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(error) => return format!("sandbox: cannot be read ({})\n", error_chain(&error)),
    };
    let trimmed = text.trim();
    if trimmed.is_empty() {
        String::new()
    } else {
        format!("{trimmed}\n")
    }
}
