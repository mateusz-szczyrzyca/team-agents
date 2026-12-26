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
    read_bounded_line(&home.sandbox_status_file(task), "sandbox", None)
}

/// The `cgroup:` line for `task`, read from `tasks/<task>/run-cgroup`; empty when no cgroup-limited run is active.
#[must_use]
pub(crate) fn cgroup_line(home: &Home, task: &TaskId) -> String {
    read_bounded_line(&home.task_run_cgroup_file(task), "cgroup", Some("cgroup: "))
}

/// The `limit:` line for `task`, read from `tasks/<task>/run-limit-hit`; empty when the last run hit no cgroup limit.
#[must_use]
pub(crate) fn limit_hit_line(home: &Home, task: &TaskId) -> String {
    read_bounded_line(&home.task_run_limit_hit_file(task), "limit", Some("limit: "))
}

/// Reads a single trimmed status line from `path` within [`MAX_SANDBOX_STATUS_BYTES`], prefixing `prefix` when given.
pub(super) fn read_bounded_line(path: &std::path::Path, label: &str, prefix: Option<&str>) -> String {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return String::new(),
        Err(error) => return format!("{label}: cannot be read ({})\n", error_chain(&error)),
    };
    let mut bytes = Vec::new();
    if let Err(error) = file.take(MAX_SANDBOX_STATUS_READ_BYTES).read_to_end(&mut bytes) {
        return format!("{label}: cannot be read ({})\n", error_chain(&error));
    }
    if bytes.len() > MAX_SANDBOX_STATUS_BYTES {
        return format!("{label}: cannot be read (exceeds {MAX_SANDBOX_STATUS_BYTES} bytes)\n");
    }
    let text = match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(error) => return format!("{label}: cannot be read ({})\n", error_chain(&error)),
    };
    let trimmed = text.trim();
    if trimmed.is_empty() {
        String::new()
    } else if let Some(prefix) = prefix {
        format!("{prefix}{trimmed}\n")
    } else {
        format!("{trimmed}\n")
    }
}
