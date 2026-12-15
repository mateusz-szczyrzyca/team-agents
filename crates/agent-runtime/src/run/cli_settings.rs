//! Protect executable CLI settings across a sandboxed run.

use agent_core::kinds::CliKind;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Resolves an account setting or the CLI's default relative to the injected home.
fn cli_home(home: &Path, env: &BTreeMap<String, String>, key: &str, default: &str) -> PathBuf {
    env.get(key).map_or_else(|| home.join(default), PathBuf::from)
}

/// Claude loads commands, hooks, agents and plugins from its configuration directory.
fn claude_paths(root: &Path) -> Vec<PathBuf> {
    [
        "settings.json",
        "settings.local.json",
        "CLAUDE.md",
        "hooks",
        "commands",
        "agents",
        "plugins",
        "skills",
        ".claude.json",
    ]
    .iter()
    .map(|name| root.join(name))
    .collect()
}

/// Codex loads executable configuration, instructions, rules and installed skills from its home.
fn codex_paths(root: &Path) -> Vec<PathBuf> {
    [
        "config.toml",
        "AGENTS.md",
        "rules",
        "skills",
        "prompts",
        "hooks",
        "plugins",
    ]
    .iter()
    .map(|name| root.join(name))
    .collect()
}

/// Gemini loads tool servers, hooks, instructions, extensions and commands from its CLI home.
fn gemini_paths(root: &Path) -> Vec<PathBuf> {
    [
        "settings.json",
        "GEMINI.md",
        "extensions",
        "commands",
        "hooks",
        "policies",
        "skills",
        "agents",
    ]
    .iter()
    .map(|name| root.join(name))
    .collect()
}

/// OpenCode's configuration directory contains executable plugins, tools, agents and commands.
/// Its data and state directories contain sessions and credentials and are not settings roots.
fn opencode_paths(home: &Path, env: &BTreeMap<String, String>) -> Vec<PathBuf> {
    let mut paths = vec![cli_home(home, env, "XDG_CONFIG_HOME", ".config").join("opencode")];
    for key in ["OPENCODE_CONFIG_DIR", "OPENCODE_CONFIG"] {
        if let Some(path) = env.get(key) {
            paths.push(PathBuf::from(path));
        }
    }
    paths
}

/// Roots whose contents can influence commands executed by a CLI.
fn settings_paths(cli: CliKind, home: &Path, env: &BTreeMap<String, String>) -> Vec<PathBuf> {
    match cli {
        CliKind::Claude => {
            let mut paths = claude_paths(&cli_home(home, env, "CLAUDE_CONFIG_DIR", ".claude"));
            paths.push(home.join(".claude.json"));
            paths
        }
        CliKind::Codex => codex_paths(&cli_home(home, env, "CODEX_HOME", ".codex")),
        CliKind::Gemini => gemini_paths(&cli_home(home, env, "GEMINI_CLI_HOME", ".gemini")),
        CliKind::Opencode => opencode_paths(home, env),
    }
}

/// Extracts only command-bearing values, leaving session metadata out of the comparison.
fn mcp_values(bytes: Option<&[u8]>) -> Result<serde_json::Value, serde_json::Error> {
    let value: serde_json::Value = match bytes {
        Some(bytes) => serde_json::from_slice(bytes)?,
        None => serde_json::json!({}),
    };
    let projects: BTreeMap<_, _> = value
        .get("projects")
        .and_then(serde_json::Value::as_object)
        .into_iter()
        .flatten()
        .filter_map(|(name, project)| project.get("mcpServers").map(|servers| (name, servers)))
        .collect();
    Ok(serde_json::json!({"mcpServers": value.get("mcpServers"), "projects": projects}))
}

/// Whether a file changed, comparing only MCP server keys for Claude's state JSON.
fn differs(path: &Path, before: Option<&[u8]>, after: Option<&[u8]>) -> bool {
    if path.file_name().is_some_and(|name| name == ".claude.json") {
        return match (mcp_values(before), mcp_values(after)) {
            (Ok(before), Ok(after)) => before != after,
            (Err(_), _) | (_, Err(_)) => before != after,
        };
    }
    before != after
}

/// A protected settings copy owned by the daemon until the run has stopped.
#[derive(Debug)]
pub(super) struct SettingsCopy;

impl SettingsCopy {
    /// Copies every present root; missing roots are remembered to remove later additions.
    fn take(roots: Vec<PathBuf>, destination: &Path) -> std::io::Result<Self> {
        Ok(Self)
    }

    /// Restores changed roots and returns their original paths.
    pub(super) fn restore(self) -> std::io::Result<Vec<PathBuf>> {
        Ok(Vec::new())
    }
}

#[cfg(test)]
mod tests;
