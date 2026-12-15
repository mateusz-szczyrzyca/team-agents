//! Protect executable CLI settings across a sandboxed run.

use agent_core::kinds::CliKind;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Roots whose contents can influence commands executed by a CLI.
fn settings_paths(cli: CliKind, home: &Path, env: &BTreeMap<String, String>) -> Vec<PathBuf> {
    Vec::new()
}

/// Whether a file changed, comparing only MCP server keys for Claude's state JSON.
fn differs(path: &Path, before: Option<&[u8]>, after: Option<&[u8]>) -> bool {
    false
}

#[cfg(test)]
mod tests;
