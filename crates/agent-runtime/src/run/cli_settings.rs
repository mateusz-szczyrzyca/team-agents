//! Protect executable CLI settings across a sandboxed run.

use super::{RunError, RunJob};
use crate::store::Home;
use agent_core::config::EnvName;
use agent_core::kinds::CliKind;
use std::collections::BTreeMap;
use std::io::{self, Read};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// Resolves an account setting or the CLI's default relative to the injected home.
fn cli_home(home: &Path, env: &BTreeMap<String, String>, key: &str, default: &str) -> PathBuf {
    env_path(env, key).unwrap_or_else(|| home.join(default))
}

/// Matches the sandbox's non-empty, trimmed, absolute account path overrides.
fn env_path(env: &BTreeMap<String, String>, key: &str) -> Option<PathBuf> {
    let value = env.get(key)?.trim();
    let path = PathBuf::from(value);
    (!value.is_empty() && path.is_absolute()).then_some(path)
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

/// `OpenCode`'s configuration directory contains executable plugins, tools, agents and commands.
/// Its data and state directories contain sessions and credentials and are not settings roots.
fn opencode_paths(home: &Path, env: &BTreeMap<String, String>) -> Vec<PathBuf> {
    let mut paths = vec![cli_home(home, env, "XDG_CONFIG_HOME", ".config").join("opencode")];
    for key in ["OPENCODE_CONFIG_DIR", "OPENCODE_CONFIG"] {
        if let Some(path) = env_path(env, key) {
            paths.push(path);
        }
    }
    paths
}

/// Roots whose contents can influence commands executed by a CLI.
fn settings_paths(cli: CliKind, home: &Path, env: &BTreeMap<String, String>) -> Vec<PathBuf> {
    match cli {
        CliKind::Claude => {
            let mut paths = claude_paths(&cli_home(home, env, "CLAUDE_CONFIG_DIR", ".claude"));
            if env_path(env, "CLAUDE_CONFIG_DIR").is_none() {
                paths.push(home.join(".claude.json"));
            }
            paths
        }
        CliKind::Codex => codex_paths(&cli_home(home, env, "CODEX_HOME", ".codex")),
        CliKind::Gemini => gemini_paths(&cli_home(home, env, "GEMINI_CLI_HOME", ".gemini")),
        CliKind::Opencode => opencode_paths(home, env),
    }
}

/// Empty server maps carry no executable settings and are equivalent to an absent key.
fn protected_mcp_servers(value: &serde_json::Value) -> Option<&serde_json::Value> {
    value
        .get("mcpServers")
        .filter(|servers| !servers.as_object().is_some_and(serde_json::Map::is_empty))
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
        .filter_map(|(name, project)| protected_mcp_servers(project).map(|servers| (name, servers)))
        .collect();
    Ok(serde_json::json!({"mcpServers": protected_mcp_servers(&value), "projects": projects}))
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

/// Maximum total settings contents accepted for one snapshot (64 MiB).
const MAX_BYTES: usize = 64 * 1024 * 1024;
/// Maximum number of settings filesystem entries in one snapshot.
const MAX_ENTRIES: usize = 8192;
/// Maximum nesting of settings directories.
const MAX_DEPTH: usize = 32;

/// A settings tree; links are recorded without following their targets.
#[derive(PartialEq, Eq)]
enum Entry {
    /// A regular settings file, with its original Unix permissions.
    File {
        /// Original file contents, omitted from debug output because settings may contain secrets.
        bytes: Vec<u8>,
        /// Original permission bits, restored after writing the file.
        mode: u32,
    },
    /// A directory and its named children.
    Directory(BTreeMap<std::ffi::OsString, Entry>),
    /// A link introduced during the run, which must be removed.
    Link,
}

impl std::fmt::Debug for Entry {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::File { bytes, mode } => formatter
                .debug_struct("File")
                .field("length", &bytes.len())
                .field("mode", mode)
                .finish(),
            Self::Directory(children) => formatter.debug_tuple("Directory").field(children).finish(),
            Self::Link => formatter.write_str("Link"),
        }
    }
}

/// Bounds filesystem traversal before allocating more memory or descending further.
#[derive(Default)]
struct Budget {
    /// Bytes left to read.
    bytes: usize,
    /// Files and directories left to visit.
    entries: usize,
}

impl Budget {
    /// A fresh bounded scan of settings.
    fn new() -> Self {
        Self {
            bytes: MAX_BYTES,
            entries: MAX_ENTRIES,
        }
    }
}

/// Reads a tree without following leaf symlinks; missing roots are legitimate settings states.
fn read_entry(path: &Path, budget: &mut Budget, depth: usize) -> io::Result<Option<Entry>> {
    if depth > MAX_DEPTH || budget.entries == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "settings tree exceeds entry or depth limit",
        ));
    }
    budget.entries -= 1;
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if meta.is_symlink() {
        return Ok(Some(Entry::Link));
    }
    if meta.is_dir() {
        let mut children = BTreeMap::new();
        for child in std::fs::read_dir(path)? {
            let child = child?;
            if let Some(entry) = read_entry(&child.path(), budget, depth + 1)? {
                children.insert(child.file_name(), entry);
            }
        }
        return Ok(Some(Entry::Directory(children)));
    }
    if !meta.is_file() || meta.len() > u64::try_from(budget.bytes).map_err(io::Error::other)? {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "settings file is not regular or exceeds size limit",
        ));
    }
    let nofollow = i32::try_from(rustix::fs::OFlags::NOFOLLOW.bits()).map_err(io::Error::other)?;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(nofollow)
        .open(path)?;
    let mut bytes = Vec::new();
    file.take(u64::try_from(budget.bytes).map_err(io::Error::other)?.saturating_add(1))
        .read_to_end(&mut bytes)?;
    budget.bytes = budget
        .bytes
        .checked_sub(bytes.len())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "settings size limit exceeded"))?;
    Ok(Some(Entry::File {
        bytes,
        mode: meta.permissions().mode() & 0o777,
    }))
}

/// Refuses baseline links so that no target outside the selected settings roots is copied or restored.
fn contains_link(entry: &Entry) -> bool {
    match entry {
        Entry::Link => true,
        Entry::File { .. } => false,
        Entry::Directory(children) => children.values().any(contains_link),
    }
}

/// The permissions to use when writing a settings tree.
#[derive(Clone, Copy)]
enum WriteMode {
    /// Backups are visible to the daemon only.
    Backup,
    /// Restored settings retain original executable bits.
    Restore,
}

/// Writes a fresh tree; backups always have private permissions, restored files keep their mode.
fn write_entry(path: &Path, entry: &Entry, mode: WriteMode) -> io::Result<()> {
    match entry {
        Entry::File {
            bytes,
            mode: original_mode,
        } => {
            use std::io::Write;
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(path)?;
            file.write_all(bytes)?;
            if matches!(mode, WriteMode::Restore) {
                file.set_permissions(std::fs::Permissions::from_mode(*original_mode))?;
            }
            file.sync_all()
        }
        Entry::Directory(children) => {
            std::fs::DirBuilder::new().mode(0o700).create(path)?;
            for (name, child) in children {
                write_entry(&path.join(name), child, mode)?;
            }
            Ok(())
        }
        Entry::Link => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "settings snapshot contains a symlink",
        )),
    }
}

/// Removes the entry itself, including replacement symlinks, never their targets.
fn remove_entry(path: &Path) -> io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => std::fs::remove_dir_all(path),
        Ok(_) => std::fs::remove_file(path),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

/// Reinstates a single command-bearing key without replacing unrelated metadata.
fn restore_key(target: &mut serde_json::Map<String, serde_json::Value>, original: &serde_json::Value) {
    if let Some(servers) = protected_mcp_servers(original) {
        target.insert("mcpServers".to_owned(), servers.clone());
    } else {
        target.remove("mcpServers");
    }
}

/// Restores Claude's MCP keys while retaining current session and project metadata.
fn repaired_json(before: Option<&Entry>, after: Option<&Entry>) -> Option<Entry> {
    let Some(Entry::File { bytes, mode }) = after else {
        return None;
    };
    let Ok(mut current) = serde_json::from_slice::<serde_json::Value>(bytes) else {
        return None;
    };
    let original = match before {
        Some(Entry::File { bytes, .. }) => match serde_json::from_slice::<serde_json::Value>(bytes) {
            Ok(original) => original,
            Err(_) => return None, // Malformed originals are restored byte for byte.
        },
        _ => serde_json::json!({}),
    };
    let target = current.as_object_mut()?;
    restore_key(target, &original);
    if let Some(projects) = target.get_mut("projects").and_then(serde_json::Value::as_object_mut) {
        for (name, project) in projects.iter_mut() {
            if let Some(project) = project.as_object_mut() {
                restore_key(
                    project,
                    original
                        .get("projects")
                        .and_then(|projects| projects.get(name))
                        .unwrap_or(&serde_json::Value::Null),
                );
            }
        }
    }
    if let Some(projects) = original.get("projects").and_then(serde_json::Value::as_object) {
        for (name, project) in projects {
            if protected_mcp_servers(project).is_some() {
                let projects = target.entry("projects").or_insert_with(|| serde_json::json!({}));
                if !projects.is_object() {
                    *projects = serde_json::json!({});
                }
                let entry = projects
                    .as_object_mut()?
                    .entry(name.clone())
                    .or_insert_with(|| serde_json::json!({}));
                if !entry.is_object() {
                    *entry = serde_json::json!({});
                }
                restore_key(entry.as_object_mut()?, project);
            }
        }
    }
    Some(Entry::File {
        bytes: current.to_string().into_bytes(),
        mode: *mode,
    })
}

/// Borrows the contents of a regular file; missing entries and links have no file contents.
fn entry_bytes(entry: Option<&Entry>) -> Option<&[u8]> {
    match entry {
        Some(Entry::File { bytes, .. }) => Some(bytes),
        _ => None,
    }
}

/// A protected settings copy owned by the daemon until the run has stopped.
#[derive(Debug)]
pub(super) struct SettingsCopy {
    /// Original roots, including absent roots, retained outside the child process.
    originals: Vec<(PathBuf, Option<Entry>)>,
    /// Protected directory used in contextual copy and restoration failures.
    destination: PathBuf,
}

/// Settings locations resolved while preparing a launch, before any backup is written.
#[derive(Debug)]
pub(super) struct SettingsPlan {
    /// Executable settings roots for this CLI account.
    roots: Vec<PathBuf>,
    /// Backup directory outside the sandbox's writable tree.
    destination: PathBuf,
}

impl SettingsPlan {
    /// Resolves settings locations without capturing files until the run actually starts.
    pub(super) fn new(job: &RunJob, home: &Home, cli_home: &Path, env: &BTreeMap<EnvName, String>) -> Self {
        let destination = home
            .records_dir(&job.task)
            .join("runs")
            .join(job.run.as_str())
            .join("cli-settings");
        let values = env
            .iter()
            .map(|(key, value)| (key.as_str().to_owned(), value.clone()))
            .collect();
        let roots = settings_paths(job.cli, cli_home, &values);
        Self { roots, destination }
    }

    /// Captures settings outside the async runtime immediately before launching the child.
    pub(super) async fn snapshot(self) -> Result<SettingsCopy, RunError> {
        let Self { roots, destination } = self;
        let copy_path = destination.clone();
        tokio::task::spawn_blocking(move || SettingsCopy::take(roots, &copy_path))
            .await
            .map_err(|source| RunError::CliSettings {
                path: destination.clone(),
                source: io::Error::other(source),
            })?
            .map_err(|source| RunError::CliSettings {
                path: destination,
                source,
            })
    }
}

impl SettingsCopy {
    /// Repairs settings after the child has been stopped, on every lifecycle outcome.
    pub(super) async fn finish(self) -> Result<(), RunError> {
        let destination = self.destination.clone();
        let files = tokio::task::spawn_blocking(move || self.restore())
            .await
            .map_err(|source| RunError::CliSettings {
                path: destination.clone(),
                source: io::Error::other(source),
            })?
            .map_err(|source| RunError::CliSettings {
                path: destination,
                source,
            })?;
        if files.is_empty() {
            Ok(())
        } else {
            Err(RunError::CliSettingsChanged { files })
        }
    }

    /// Copies every present root; missing roots are remembered to remove later additions.
    fn take(roots: Vec<PathBuf>, destination: &Path) -> io::Result<Self> {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(destination)?;
        let mut originals = Vec::new();
        let mut budget = Budget::new();
        for (index, path) in roots.into_iter().enumerate() {
            let original = read_entry(&path, &mut budget, 0)?;
            if let Some(entry) = &original {
                if contains_link(entry) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "settings contain a symlink",
                    ));
                }
                write_entry(&destination.join(index.to_string()), entry, WriteMode::Backup)?;
            }
            originals.push((path, original));
        }
        Ok(Self {
            originals,
            destination: destination.to_owned(),
        })
    }

    /// Restores changed roots and returns their original paths.
    pub(super) fn restore(self) -> io::Result<Vec<PathBuf>> {
        let mut changed = Vec::new();
        for (path, original) in self.originals {
            let current = match read_entry(&path, &mut Budget::new(), 0) {
                Ok(current) => current,
                Err(error) => {
                    // An unreadable or oversized replacement is repaired from the original, never accepted.
                    tracing::warn!(path = ?path, %error, "cannot compare changed CLI settings; restoring original");
                    remove_entry(&path)?;
                    if let Some(entry) = &original {
                        write_entry(&path, entry, WriteMode::Restore)?;
                    }
                    changed.push(path);
                    continue;
                }
            };
            let is_json = path.file_name().is_some_and(|name| name == ".claude.json");

            if original == current
                || (is_json
                    && matches!(&current, None | Some(Entry::File { .. }))
                    && !differs(&path, entry_bytes(original.as_ref()), entry_bytes(current.as_ref())))
            {
                continue;
            }
            let repaired = if is_json {
                repaired_json(original.as_ref(), current.as_ref())
            } else {
                None
            };
            remove_entry(&path)?;
            if let Some(entry) = repaired.as_ref().or(original.as_ref()) {
                write_entry(&path, entry, WriteMode::Restore)?;
            }
            changed.push(path);
        }
        Ok(changed)
    }
}

#[cfg(test)]
mod tests;
