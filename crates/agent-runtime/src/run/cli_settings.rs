//! Protect executable CLI settings across a sandboxed run.

use super::{RunError, RunJob};
use crate::store::Home;
use agent_core::config::EnvName;
use agent_core::kinds::CliKind;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::{self, Read, Write};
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

/// Settings roots together with CLI-maintained paths outside the repair boundary.
#[derive(Debug)]
struct SettingsRoots {
    /// Files and trees whose command-bearing contents are protected.
    paths: Vec<PathBuf>,
    /// Exact subtrees left to the CLI: Claude's sync paths, Codex's plugin cache and its staging directories (the
    /// CLI syncs the curated remote plugins there by itself; `config.toml`, which enables a plugin, stays protected), and
    /// `OpenCode`'s package trees.
    excluded: Vec<PathBuf>,
}

impl SettingsRoots {
    /// Resolves the protection boundary for one CLI account.
    fn for_cli(cli: CliKind, home: &Path, env: &BTreeMap<String, String>) -> Self {
        Self {
            paths: settings_paths(cli, home, env),
            excluded: if cli == CliKind::Claude {
                [
                    "plugins/synced",
                    "plugins/store",
                    "plugins/.last_inuse_sweep",
                    "plugins/plugin-directory-cache-v2.json",
                    "skills/synced",
                ]
                .iter()
                .map(|path| cli_home(home, env, "CLAUDE_CONFIG_DIR", ".claude").join(path))
                .collect()
            } else if cli == CliKind::Opencode {
                opencode_package_trees(home, env)
            } else if cli == CliKind::Codex {
                [
                    "plugins/cache",
                    "plugins/.remote-plugin-install-staging",
                    "plugins/.marketplace-plugin-source-staging",
                ]
                .iter()
                .map(|path| cli_home(home, env, "CODEX_HOME", ".codex").join(path))
                .collect()
            } else {
                Vec::new()
            },
        }
    }
}

/// The package trees `OpenCode` installs into its configuration directories: its plugin SDK's dependencies, with npm's
/// executable links. The CLI rewrites them itself; `package.json`, which names what it installs, stays protected.
fn opencode_package_trees(home: &Path, env: &BTreeMap<String, String>) -> Vec<PathBuf> {
    let mut roots = vec![cli_home(home, env, "XDG_CONFIG_HOME", ".config").join("opencode")];
    roots.extend(env_path(env, "OPENCODE_CONFIG_DIR"));
    roots.into_iter().map(|root| root.join("node_modules")).collect()
}

impl From<Vec<PathBuf>> for SettingsRoots {
    fn from(paths: Vec<PathBuf>) -> Self {
        Self {
            paths,
            excluded: Vec::new(),
        }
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
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
enum Entry {
    /// A regular settings file, with its original Unix permissions.
    File {
        /// Original file contents, omitted from debug output because settings may contain secrets.
        bytes: Vec<u8>,
        /// Original permission bits, restored after writing the file.
        mode: u32,
    },
    /// A directory and its named children.
    Directory(
        #[serde(serialize_with = "serialize_children", deserialize_with = "deserialize_children")]
        BTreeMap<std::ffi::OsString, Entry>,
    ),
    /// A link introduced during the run, which must be removed.
    Link,
}

/// Encodes names as sequence elements, preserving non-UTF-8 Unix names in retained copies.
fn serialize_children<S: serde::Serializer>(
    children: &BTreeMap<std::ffi::OsString, Entry>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.collect_seq(children)
}

/// Loads the same entry representation without requiring UTF-8 map keys.
fn deserialize_children<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<std::ffi::OsString, Entry>, D::Error> {
    Vec::<(std::ffi::OsString, Entry)>::deserialize(deserializer).map(|pairs| pairs.into_iter().collect())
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
    /// Refuses another untrusted node before descending or allocating.
    fn check(&self, depth: usize) -> io::Result<()> {
        if depth > MAX_DEPTH || self.entries == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "settings entry or depth limit exceeded",
            ));
        }
        Ok(())
    }

    /// A fresh bounded scan of settings.
    fn new() -> Self {
        Self {
            bytes: MAX_BYTES,
            entries: MAX_ENTRIES,
        }
    }
}

/// Levels below the Claude plugin cache down to one plugin version: marketplace, plugin, version.
const CLAUDE_PLUGIN_VERSION_DEPTH: usize = 3;

/// The directory in which a running Claude session marks a plugin version in use, one file per process.
const CLAUDE_IN_USE: &str = ".in_use";

/// The plugin cache of the Claude home whose sync paths are excluded; `None` for the other CLIs.
fn claude_plugin_cache(excluded: &[PathBuf]) -> Option<PathBuf> {
    excluded
        .iter()
        .find(|path| path.ends_with("plugins/store"))
        .and_then(|store| store.parent())
        .map(|plugins| plugins.join("cache"))
}

/// Levels of `path` below the Claude plugin cache, or `None` outside it.
fn plugin_cache_depth(path: &Path, excluded: &[PathBuf]) -> Option<usize> {
    let cache = claude_plugin_cache(excluded)?;
    path.strip_prefix(cache).ok().map(|rest| rest.components().count())
}

/// Whether a path is left to the CLI: an exact excluded path, or the in-use markers of one plugin version,
/// which every Claude session writes at start and removes at exit (#882).
fn is_excluded(path: &Path, excluded: &[PathBuf]) -> bool {
    excluded.iter().any(|ignored| ignored == path)
        || (path.file_name().is_some_and(|name| name == CLAUDE_IN_USE)
            && plugin_cache_depth(path, excluded) == Some(CLAUDE_PLUGIN_VERSION_DEPTH + 1))
}

/// Whether a directory holds excluded children and must be repaired child by child.
fn holds_exclusions(path: &Path, excluded: &[PathBuf]) -> bool {
    excluded.iter().any(|ignored| ignored.parent() == Some(path))
        || plugin_cache_depth(path, excluded).is_some_and(|depth| depth <= CLAUDE_PLUGIN_VERSION_DEPTH)
}

/// Reads a tree without following leaf symlinks; missing roots are legitimate settings states.
fn read_entry(path: &Path, budget: &mut Budget, depth: usize, excluded: &[PathBuf]) -> io::Result<Option<Entry>> {
    if is_excluded(path, excluded) {
        return Ok(None);
    }
    read_entry_inner(path, budget, depth, excluded).map_err(|error| settings_io(path, error))
}

/// Attaches the deepest failing path while retaining the original IO error kind.
#[derive(Debug)]
struct SettingsIo {
    /// Settings entry or backup that failed.
    path: PathBuf,
    /// Underlying filesystem error.
    source: io::Error,
}

impl std::fmt::Display for SettingsIo {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}: {}", self.path.display(), self.source)
    }
}

impl std::error::Error for SettingsIo {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

/// Adds filesystem context once, so an enclosing directory does not hide a child's failure.
fn settings_io(path: &Path, error: io::Error) -> io::Error {
    if error
        .get_ref()
        .and_then(|source| source.downcast_ref::<SettingsIo>())
        .is_some()
    {
        error
    } else {
        io::Error::new(
            error.kind(),
            SettingsIo {
                path: path.to_owned(),
                source: error,
            },
        )
    }
}

/// Converts a contextual IO error to the run operation's typed error.
fn run_settings_io(fallback: &Path, source: io::Error) -> RunError {
    let path = source
        .get_ref()
        .and_then(|error| error.downcast_ref::<SettingsIo>())
        .map_or_else(|| fallback.to_owned(), |error| error.path.clone());
    RunError::CliSettings { path, source }
}

/// Reads one filesystem node; recursive calls preserve the offending child's path.
fn read_entry_inner(path: &Path, budget: &mut Budget, depth: usize, excluded: &[PathBuf]) -> io::Result<Option<Entry>> {
    budget.check(depth)?;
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
            if let Some(entry) = read_entry(&child.path(), budget, depth + 1, excluded)? {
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

/// Finds a baseline symlink without following its target.
fn linked_path(path: &Path, entry: &Entry) -> Option<PathBuf> {
    match entry {
        Entry::Link => Some(path.to_owned()),
        Entry::File { .. } => None,
        Entry::Directory(children) => children
            .iter()
            .find_map(|(name, child)| linked_path(&path.join(name), child)),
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

/// Adds owner access to a directory through a no-follow descriptor, never to a symlink target.
fn directory_access(path: &Path) -> io::Result<()> {
    let meta = std::fs::symlink_metadata(path)?;
    if !meta.is_dir() {
        return Ok(());
    }
    let flags = rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::DIRECTORY;
    let directory = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(i32::try_from(flags.bits()).map_err(io::Error::other)?)
        .open(path)?;
    directory.set_permissions(std::fs::Permissions::from_mode(meta.permissions().mode() | 0o700))
}

/// Makes nested directories removable without following any symlinks.
fn removable_tree(path: &Path) -> io::Result<()> {
    if std::fs::symlink_metadata(path)?.is_dir() {
        directory_access(path)?;
        for child in std::fs::read_dir(path)? {
            removable_tree(&child?.path())?;
        }
    }
    Ok(())
}

/// Removes the entry itself, including replacement symlinks, never their targets.
fn remove_entry(path: &Path) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        directory_access(parent)?;
    }
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => {
            removable_tree(path)?;
            std::fs::remove_dir_all(path)
        }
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
        mode: match before {
            Some(Entry::File { mode, .. }) => *mode,
            _ => *mode,
        },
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
    /// CLI-maintained paths are never scanned or repaired.
    excluded: Vec<PathBuf>,
    /// Protected directory used in contextual copy and restoration failures.
    destination: PathBuf,
    /// Protected lock acquired only while checking or repairing shared roots.
    transaction: Option<PathBuf>,
}

/// Settings locations resolved while preparing a launch, before any backup is written.
#[derive(Debug)]
pub(super) struct SettingsPlan {
    /// Executable settings roots for this CLI account.
    roots: SettingsRoots,
    /// Retained account baselines outside every run's writable paths.
    trusted: PathBuf,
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
        let roots = SettingsRoots::for_cli(job.cli, cli_home, &values);
        Self {
            roots,
            destination,
            trusted: home.root().join("records/cli-settings-trusted"),
        }
    }

    /// Captures settings outside the async runtime immediately before launching the child.
    pub(super) async fn snapshot(self) -> Result<SettingsCopy, RunError> {
        let Self {
            roots,
            destination,
            trusted,
        } = self;
        let copy_path = destination.clone();
        tokio::task::spawn_blocking(move || take_trusted(roots, &copy_path, &trusted))
            .await
            .map_err(|source| RunError::CliSettings {
                path: destination.clone(),
                source: io::Error::other(source),
            })?
    }
}

/// A retained baseline includes its identity so hash collisions fail closed instead of restoring another root.
#[derive(Serialize, Deserialize)]
struct TrustedRoot {
    /// Canonical parent and unchanged leaf name, identifying this settings root across aliases.
    path: PathBuf,
    /// The original contents and modes; absence remains authoritative for later additions.
    original: Option<Entry>,
}

/// Resolves parent aliases without following a root that may itself be an unsafe symlink.
fn root_identity(path: &Path) -> io::Result<PathBuf> {
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return path.canonicalize();
    };
    let parent = match parent.canonicalize() {
        Ok(parent) => parent,
        Err(error) if error.kind() == io::ErrorKind::NotFound => root_identity(parent)?,
        Err(error) => return Err(error),
    };
    Ok(parent.join(name))
}

/// Uses a fixed FNV-1a key across compiler versions; the stored full path verifies collisions.
fn trusted_name(path: &Path) -> String {
    let hash = path
        .as_os_str()
        .as_encoded_bytes()
        .iter()
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3)
        });
    format!("{hash:016x}.json")
}

/// Serializes baseline transactions without holding a lock across the CLI's lifetime.
fn lock_transaction(path: &Path) -> io::Result<std::fs::File> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(i32::try_from(rustix::fs::OFlags::NOFOLLOW.bits()).map_err(io::Error::other)?)
        .open(path)
        .map_err(|error| settings_io(path, error))?;
    rustix::fs::flock(&file, rustix::fs::FlockOperation::LockExclusive)
        .map_err(|error| settings_io(path, io::Error::from(error)))?;
    Ok(file)
}

/// Checks the common trusted baseline before launch; clean runs can then overlap without contaminating it.
fn take_trusted(roots: impl Into<SettingsRoots>, destination: &Path, trusted: &Path) -> Result<SettingsCopy, RunError> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(trusted)
        .map_err(|error| run_settings_io(trusted, error))?;
    let transaction_path = trusted.join(".transaction.lock");
    let transaction = lock_transaction(&transaction_path).map_err(|error| run_settings_io(trusted, error))?;
    let SettingsRoots { paths, excluded } = roots.into();
    let mut selected = Vec::new();
    let mut records = Vec::new();
    for path in paths {
        let identity = root_identity(&path).map_err(|error| run_settings_io(&path, error))?;
        if records.iter().any(|(prior, _)| prior == &identity) {
            continue; // Repeated optional OpenCode roots share one authoritative record.
        }
        let record = trusted.join(trusted_name(&identity));
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(
                i32::try_from(rustix::fs::OFlags::NOFOLLOW.bits())
                    .map_err(|error| run_settings_io(&record, io::Error::other(error)))?,
            )
            .open(&record)
            .map_err(|error| run_settings_io(&record, error))?;
        records.push((identity, file));
        selected.push(path);
    }
    let mut copy = SettingsCopy::take(
        SettingsRoots {
            paths: selected,
            excluded,
        },
        destination,
    )
    .map_err(|error| run_settings_io(destination, error))?;
    for ((_, original), (identity, file)) in copy.originals.iter_mut().zip(&mut records) {
        let record = trusted.join(trusted_name(identity));
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)
            .map_err(|error| run_settings_io(&record, error))?;
        if bytes.is_empty() {
            let baseline = TrustedRoot {
                path: identity.clone(),
                original: original.clone(),
            };
            let bytes =
                serde_json::to_vec(&baseline).map_err(|error| run_settings_io(&record, io::Error::other(error)))?;
            file.write_all(&bytes)
                .and_then(|()| file.sync_all())
                .map_err(|error| run_settings_io(&record, error))?;
        } else {
            let baseline: TrustedRoot =
                serde_json::from_slice(&bytes).map_err(|error| run_settings_io(&record, io::Error::other(error)))?;
            if baseline.path != *identity {
                return Err(run_settings_io(
                    &record,
                    io::Error::new(io::ErrorKind::InvalidData, "trusted settings path collision"),
                ));
            }
            *original = baseline.original;
        }
    }
    copy.transaction = Some(transaction_path);
    let files = copy.repair().map_err(|error| run_settings_io(destination, error))?;
    drop(transaction);
    if files.is_empty() {
        Ok(copy)
    } else {
        Err(RunError::CliSettingsChanged { files })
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
            .map_err(|source| run_settings_io(&destination, source))?;
        if files.is_empty() {
            Ok(())
        } else {
            Err(RunError::CliSettingsChanged { files })
        }
    }

    /// Copies every present root; missing roots are remembered to remove later additions.
    fn take(roots: impl Into<SettingsRoots>, destination: &Path) -> io::Result<Self> {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(destination)?;
        let SettingsRoots { paths, excluded } = roots.into();
        let mut originals = Vec::new();
        let mut budget = Budget::new();
        for (index, path) in paths.into_iter().enumerate() {
            let original = read_entry(&path, &mut budget, 0, &excluded)?;
            if let Some(entry) = &original {
                if let Some(link) = linked_path(&path, entry) {
                    return Err(settings_io(
                        &link,
                        io::Error::new(io::ErrorKind::InvalidInput, "settings contain a symlink"),
                    ));
                }
                write_entry(&destination.join(index.to_string()), entry, WriteMode::Backup)?;
            }
            originals.push((path, original));
        }
        Ok(Self {
            originals,
            excluded,
            destination: destination.to_owned(),
            transaction: None,
        })
    }

    /// Restores every root even after an error; reports all failed paths together.
    pub(super) fn restore(self) -> io::Result<Vec<PathBuf>> {
        let transaction = self.transaction.as_deref().map(lock_transaction).transpose()?;
        let result = self.repair();
        drop(transaction);
        result
    }

    /// Compares and repairs all roots while the caller owns the baseline transaction.
    fn repair(&self) -> io::Result<Vec<PathBuf>> {
        let mut changed = Vec::new();
        let mut errors = Vec::new();
        for (path, original) in &self.originals {
            match restore_root(path, original.as_ref(), &self.excluded, &mut Budget::new(), 0) {
                Ok(true) => changed.push(path.clone()),
                Ok(false) => {}
                Err(error) => errors.push((path.clone(), error)),
            }
        }
        if let Some((path, first)) = errors.first() {
            let details = errors
                .iter()
                .map(|(path, error)| format!("{}: {error}", path.display()))
                .collect::<Vec<_>>()
                .join("; ");
            return Err(settings_io(path, io::Error::new(first.kind(), details)));
        }
        Ok(changed)
    }
}

/// Repairs a changed or unreadable root; unprotected Claude session metadata is preserved.
fn restore_root(
    path: &Path,
    original: Option<&Entry>,
    excluded: &[PathBuf],
    budget: &mut Budget,
    depth: usize,
) -> io::Result<bool> {
    if is_excluded(path, excluded) {
        return Ok(false);
    }
    budget.check(depth).map_err(|error| settings_io(path, error))?;
    if holds_exclusions(path, excluded) {
        return restore_partial(path, original, excluded, budget, depth);
    }
    let (current, readable) = match read_entry(path, budget, depth, excluded) {
        Ok(current) => (current, true),
        // A partial scan failure must not trigger unbounded recursive deletion.
        Err(error) if depth > 0 => return Err(error),
        Err(error) => {
            tracing::warn!(?path, %error, "cannot compare changed CLI settings; restoring original");
            (None, false)
        }
    };
    let is_json = path.file_name().is_some_and(|name| name == ".claude.json");
    if readable
        && (original == current.as_ref()
            || (is_json
                && matches!(&current, None | Some(Entry::File { .. }))
                && !differs(path, entry_bytes(original), entry_bytes(current.as_ref()))))
    {
        return Ok(false);
    }
    let repaired = (is_json && readable)
        .then(|| repaired_json(original, current.as_ref()))
        .flatten();
    remove_entry(path)?;
    if let Some(entry) = repaired.as_ref().or(original) {
        write_entry(path, entry, WriteMode::Restore)?;
    }
    Ok(true)
}

/// Streams current children, retaining only bounded baseline references and preserving excluded subtrees.
fn restore_partial(
    path: &Path,
    original: Option<&Entry>,
    excluded: &[PathBuf],
    budget: &mut Budget,
    depth: usize,
) -> io::Result<bool> {
    let current = match std::fs::symlink_metadata(path) {
        Ok(meta) => Some(meta),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(settings_io(path, error)),
    };
    let scalar = matches!(original, Some(Entry::File { .. } | Entry::Link));
    if scalar && !current.as_ref().is_some_and(std::fs::Metadata::is_dir) {
        return restore_root(path, original, &[], budget, depth);
    }
    budget.entries -= 1;
    let mut remaining = match original {
        Some(Entry::Directory(children)) => children.iter().collect::<BTreeMap<_, _>>(),
        _ => BTreeMap::new(),
    };
    let mut changed = false;
    match current {
        Some(meta) if meta.is_dir() => {
            directory_access(path)?;
            for child in std::fs::read_dir(path)? {
                let child = child?;
                let original = remaining.remove(&child.file_name());
                changed |= restore_root(&child.path(), original, excluded, budget, depth + 1)?;
            }
        }
        Some(_) => {
            remove_entry(path)?;
            changed = true;
        }
        None => {}
    }
    for (name, original) in remaining {
        let child = path.join(name);
        if is_excluded(&child, excluded) {
            continue;
        }
        std::fs::create_dir_all(path)?;
        changed |= restore_root(&child, Some(original), excluded, budget, depth + 1)?;
    }
    if scalar && std::fs::read_dir(path)?.next().transpose()?.is_none() {
        return restore_root(path, original, &[], budget, depth);
    }
    Ok(changed)
}

#[cfg(test)]
mod tests;
