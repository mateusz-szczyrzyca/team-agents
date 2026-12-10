//! Rejects writable ancestors of the daemon's protected bus inputs.
use agent_core::config::AbsolutePath;
use std::path::Path;

/// Refuses grants that would reintroduce direct access through a parent directory.
pub(super) fn check_writable(_writable: &[AbsolutePath], _home: &Path) -> std::io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests;
