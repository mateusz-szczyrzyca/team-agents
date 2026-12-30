//! Linux Landlock sandboxing from a `sandbox-rules.json` file.
//!
//! Reads and validates the rules contract shared between the daemon and `agent sandbox-exec`, probes the running
//! kernel's Landlock capabilities, decides which protections hold (never silently falling back to unrestricted
//! execution), and applies the Landlock ruleset to the calling thread before `exec`.

use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};

use agent_core::config::{AbsolutePath, InvalidValue};
use serde::Deserialize;
use thiserror::Error;

#[cfg(target_os = "linux")]
mod linux;

#[cfg(test)]
mod tests;

/// Latest supported schema version of `sandbox-rules.json`; version 1 remains readable.
pub const RULES_VERSION: u32 = 2;

/// Schema version before executable-file lists were introduced.
const LEGACY_RULES_VERSION: u32 = 1;

/// Exit status of `agent sandbox-exec` when the host OS or kernel lacks the Landlock support required by the rules
/// file (POSIX/GNU wrapper convention, distinct from the wrapped program's own exit codes).
pub const SANDBOX_UNAVAILABLE_EXIT: u8 = 125;

/// Environment variable removed from every sandboxed process so it cannot reach the user's D-Bus session.
pub const STRIPPED_DBUS_ENV: &str = "DBUS_SESSION_BUS_ADDRESS";

/// Restriction mode derived from [`SandboxRules`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SandboxMode {
    /// Writes are restricted to `writable`; reads are unrestricted.
    Writes,
    /// Writes are restricted to `writable`, and reads to `readable` plus `writable`; an execution list narrows exec.
    Full,
}

impl SandboxMode {
    /// Canonical lowercase name used in the status line.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Writes => "writes",
            Self::Full => "full",
        }
    }
}

/// Optional kernel-version-dependent protection requested in `sandbox-rules.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SandboxScope {
    /// Restrict sending signals to processes outside the sandbox (`LANDLOCK_SCOPE_SIGNAL`, ABI v6+).
    Signals,
    /// Restrict connecting to abstract UNIX domain sockets outside the sandbox
    /// (`LANDLOCK_SCOPE_ABSTRACT_UNIX_SOCKET`, ABI v6+).
    AbstractSockets,
    /// Restrict connecting to pathname UNIX domain sockets outside the allowed paths
    /// (`LANDLOCK_ACCESS_FS_RESOLVE_UNIX`, ABI v9+, applied in `full` mode or with connect-only places).
    UnixPaths,
}

impl SandboxScope {
    /// Canonical lowercase name used in `sandbox-rules.json` and the status line.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Signals => "signals",
            Self::AbstractSockets => "abstract_sockets",
            Self::UnixPaths => "unix_paths",
        }
    }

    /// Parses one scope name from `sandbox-rules.json`.
    fn parse(raw: &str) -> Result<Self, RulesError> {
        match raw {
            "signals" => Ok(Self::Signals),
            "abstract_sockets" => Ok(Self::AbstractSockets),
            "unix_paths" => Ok(Self::UnixPaths),
            _ => Err(RulesError::UnknownScope { scope: raw.to_owned() }),
        }
    }
}

/// Deserializes `readable` while requiring the key to be present (`null` for `writes` mode, or a path list for
/// `full` mode); without `deserialize_with`, serde silently treats a missing `Option` field as `None`.
fn deserialize_required_readable<'de, D>(deserializer: D) -> Result<Option<Vec<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<Vec<String>>::deserialize(deserializer)
}

/// Keeps an absent optional path list distinct from a malformed null value.
fn deserialize_optional_paths<'de, D>(deserializer: D) -> Result<Option<Vec<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Vec::<String>::deserialize(deserializer).map(Some)
}

/// Raw JSON layout of `sandbox-rules.json` prior to domain validation.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRules {
    /// Schema version (legacy or the latest supported version).
    version: u32,
    /// Raw writable path strings.
    writable: Vec<String>,
    /// Write-without-removal paths, absent in older documents.
    #[serde(default, deserialize_with = "deserialize_optional_paths")]
    writable_no_remove: Option<Vec<String>>,
    /// Raw readable path strings (`None` for `writes` mode, `Some` for `full` mode); key must be present.
    #[serde(deserialize_with = "deserialize_required_readable")]
    readable: Option<Vec<String>>,
    /// Exact executable file paths, absent in legacy documents.
    #[serde(default, deserialize_with = "deserialize_optional_paths")]
    executable: Option<Vec<String>>,
    /// Socket paths that grant only connection rights.
    #[serde(default)]
    connectable: Vec<String>,
    /// Raw optional scope names.
    scopes: Vec<String>,
    /// Raw teammate entries among `readable`, opened without following a link; absent in older documents.
    #[serde(default)]
    teammate_readable: Vec<String>,
    /// Protected CLI directories that are the run's own CLI state (#875); absent in rules written before it.
    #[serde(default)]
    cli_state: Vec<String>,
}

/// Validates a list of raw path strings from `field` as [`AbsolutePath`]s.
fn validate_paths(field: &'static str, raw_paths: Vec<String>) -> Result<Vec<AbsolutePath>, RulesError> {
    let mut out = Vec::with_capacity(raw_paths.len());
    for raw in raw_paths {
        if !Path::new(&raw).is_absolute() {
            return Err(RulesError::RelativePath { field, path: raw });
        }
        let path = AbsolutePath::try_from(raw.clone()).map_err(|source| RulesError::InvalidPath {
            field,
            path: raw,
            source,
        })?;
        out.push(path);
    }
    Ok(out)
}

/// Validated rules parsed from `sandbox-rules.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxRules {
    /// Absolute paths writable (and readable) with everything beneath them.
    writable: Vec<AbsolutePath>,
    /// Absolute places granting writes without execute or removal rights.
    writable_no_remove: Vec<AbsolutePath>,
    /// `None` leaves reading unrestricted (`writes` mode); `Some` restricts reading to these plus `writable`.
    /// Execution follows these grants only when no executable list is present.
    readable: Option<Vec<AbsolutePath>>,
    /// Exact executable files, or legacy execution grants when absent.
    executable: Option<Vec<AbsolutePath>>,
    /// Socket paths granted only permission to connect.
    connectable: Vec<AbsolutePath>,
    /// Deduplicated optional kernel scopes in canonical order.
    scopes: Vec<SandboxScope>,
    /// Entries of `readable` that are teammates' entries, opened without following a link.
    teammate_readable: Vec<AbsolutePath>,
    /// Protected CLI directories that the run may write because they are its own CLI's fixed state, such as agy's
    /// `~/.gemini` (#875). Each is also listed in `writable`; empty for every other CLI.
    cli_state: Vec<AbsolutePath>,
}

impl SandboxRules {
    /// Places writable without execute or removal rights.
    #[must_use]
    pub fn writable_no_remove(&self) -> &[AbsolutePath] {
        &self.writable_no_remove
    }

    /// The exact executable files, or legacy execution grants when absent.
    #[must_use]
    pub fn executable(&self) -> Option<&[AbsolutePath]> {
        self.executable.as_deref()
    }

    /// Socket paths granted only permission to connect.
    #[must_use]
    pub fn connectable(&self) -> &[AbsolutePath] {
        &self.connectable
    }

    /// Teammate entries among the readable paths, opened without following a link.
    #[must_use]
    pub fn teammate_readable(&self) -> &[AbsolutePath] {
        &self.teammate_readable
    }

    /// The protected CLI directories that this run may write because they are its own CLI's fixed state (#875).
    #[must_use]
    pub fn cli_state(&self) -> &[AbsolutePath] {
        &self.cli_state
    }

    /// Parses and validates a JSON rules document.
    ///
    /// # Errors
    /// [`RulesError`] when the JSON is malformed, uses an unsupported `version`, contains a relative or invalid path,
    /// names an unknown scope, or attaches an executable or write-without-removal list to version 1.
    pub fn parse(json: &str) -> Result<Self, RulesError> {
        let raw: RawRules = serde_json::from_str(json).map_err(|source| RulesError::Parse { source })?;
        if raw.version != LEGACY_RULES_VERSION && raw.version != RULES_VERSION {
            return Err(RulesError::UnsupportedVersion { version: raw.version });
        }
        if raw.version == LEGACY_RULES_VERSION && raw.executable.is_some() {
            return Err(RulesError::ExecutableRequiresVersion2);
        }
        if raw.version == LEGACY_RULES_VERSION && raw.writable_no_remove.is_some() {
            return Err(RulesError::WritableNoRemoveRequiresVersion2);
        }
        let writable_no_remove = validate_paths("writable_no_remove", raw.writable_no_remove.unwrap_or_default())?;
        let executable = raw
            .executable
            .map(|paths| validate_paths("executable", paths))
            .transpose()?;
        let connectable = validate_paths("connectable", raw.connectable)?;
        let cli_state = validate_paths("cli_state", raw.cli_state)?;
        let writable = validate_paths("writable", raw.writable)?;
        let readable = raw
            .readable
            .map(|paths| validate_paths("readable", paths))
            .transpose()?;
        let teammate_readable = validate_paths("teammate_readable", raw.teammate_readable)?;
        let mut scope_set = BTreeSet::new();
        for scope in &raw.scopes {
            scope_set.insert(SandboxScope::parse(scope)?);
        }
        Ok(Self {
            writable_no_remove,
            executable,
            writable,
            readable,
            connectable,
            scopes: scope_set.into_iter().collect(),
            teammate_readable,
            cli_state,
        })
    }

    /// Reads, parses, and validates a `sandbox-rules.json` file from disk.
    ///
    /// # Errors
    /// [`RulesError::Read`] when the file cannot be read, or any validation variant of [`RulesError`].
    pub fn from_file(path: &Path) -> Result<Self, RulesError> {
        let text = std::fs::read_to_string(path).map_err(|source| RulesError::Read {
            path: path.to_owned(),
            source,
        })?;
        Self::parse(&text)
    }

    /// Whether these rules ask for `writes` or `full` mode.
    #[must_use]
    pub const fn mode(&self) -> SandboxMode {
        match self.readable {
            None => SandboxMode::Writes,
            Some(_) => SandboxMode::Full,
        }
    }

    /// Writable (and readable) absolute paths.
    #[must_use]
    pub fn writable(&self) -> &[AbsolutePath] {
        &self.writable
    }

    /// Extra readable paths in `full` mode, or `None` in `writes` mode; execution also depends on [`Self::executable`].
    #[must_use]
    pub fn readable(&self) -> Option<&[AbsolutePath]> {
        self.readable.as_deref()
    }

    /// Requested optional kernel scopes in canonical order.
    #[must_use]
    pub fn scopes(&self) -> &[SandboxScope] {
        &self.scopes
    }
}

/// Why reading or validating `sandbox-rules.json` failed.
#[derive(Debug, Error)]
pub enum RulesError {
    /// A write-without-removal list requires the version 2 contract.
    #[error("sandbox writable_no_remove list requires rules version 2")]
    WritableNoRemoveRequiresVersion2,

    /// An execution list requires the version 2 contract.
    #[error("sandbox executable list requires rules version 2")]
    ExecutableRequiresVersion2,

    /// The rules file could not be read from disk.
    #[error("cannot read sandbox rules file {path:?}")]
    Read {
        /// File that was being read.
        path: PathBuf,
        /// Underlying OS error.
        #[source]
        source: io::Error,
    },
    /// The rules file is not valid JSON matching the schema.
    #[error("invalid sandbox rules JSON")]
    Parse {
        /// Parser error with line and column.
        #[source]
        source: serde_json::Error,
    },
    /// The `version` field is neither legacy nor the latest supported version.
    #[error("unsupported sandbox rules version {version} (expected {LEGACY_RULES_VERSION} or {RULES_VERSION})")]
    UnsupportedVersion {
        /// Version number found in the file.
        version: u32,
    },
    /// A path in a rules path list is not absolute.
    #[error("sandbox rules {field} entry {path:?} must be an absolute path")]
    RelativePath {
        /// Field name such as `"writable"` or `"executable"`.
        field: &'static str,
        /// The offending raw path string.
        path: String,
    },
    /// A path in a path list failed path validation (for example, contains NUL or exceeds length limit).
    #[error("invalid sandbox rules {field} entry {path:?}")]
    InvalidPath {
        /// Field name such as `"writable"` or `"executable"`.
        field: &'static str,
        /// The offending raw path string.
        path: String,
        /// Validation failure from [`AbsolutePath`].
        #[source]
        source: InvalidValue,
    },
    /// An entry in `scopes` is not one of the known scope names.
    #[error("unknown sandbox scope {scope:?}")]
    UnknownScope {
        /// The unrecognised scope string.
        scope: String,
    },
}

/// Optional Landlock scopes supported by the running Linux kernel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SupportedScopes {
    /// Kernel supports `LANDLOCK_SCOPE_SIGNAL` (ABI v6+).
    pub signals: bool,
    /// Kernel supports `LANDLOCK_SCOPE_ABSTRACT_UNIX_SOCKET` (ABI v6+).
    pub abstract_sockets: bool,
    /// Kernel supports `LANDLOCK_ACCESS_FS_RESOLVE_UNIX` (ABI v9+).
    pub unix_paths: bool,
}

/// Capabilities reported by probing the running Linux kernel's Landlock ABI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LandlockCapabilities {
    /// Kernel supports filesystem write restrictions including `Refer` and `Truncate` (ABI v3+).
    pub fs_write: bool,
    /// Kernel supports filesystem read and execute restrictions (ABI v1+).
    pub fs_read: bool,
    /// Kernel supports `AccessFs::IoctlDev` (ABI v5+).
    pub ioctl_dev: bool,
    /// Optional scopes supported by the kernel.
    pub scopes: SupportedScopes,
}

/// What the host OS and kernel support for Landlock sandboxing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KernelSupport {
    /// Non-Linux host where Landlock does not exist.
    UnsupportedOs,
    /// Linux host where Landlock is not compiled in or not enabled at boot.
    NoLandlock,
    /// Linux host with Landlock enabled and the probed capabilities.
    Landlock(LandlockCapabilities),
}

/// Protections that will be enforced after matching [`SandboxRules`] against [`KernelSupport`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxPlan {
    /// Restriction mode (`writes` or `full`).
    mode: SandboxMode,
    /// Requested scopes supported by this kernel and valid for `mode`.
    active_scopes: Vec<SandboxScope>,
    /// Whether `AccessFs::IoctlDev` (ABI v5+) is available and should be enforced.
    ioctl_dev: bool,
}

impl SandboxPlan {
    /// The restriction mode that will be enforced.
    #[must_use]
    pub const fn mode(&self) -> SandboxMode {
        self.mode
    }

    /// The optional kernel scopes that will be enforced, in canonical order.
    #[must_use]
    pub fn active_scopes(&self) -> &[SandboxScope] {
        &self.active_scopes
    }

    /// Whether `scope` will be enforced.
    #[must_use]
    pub fn has_scope(&self, scope: SandboxScope) -> bool {
        self.active_scopes.contains(&scope)
    }

    /// Whether `AccessFs::IoctlDev` will be enforced.
    #[cfg(target_os = "linux")]
    #[must_use]
    pub(crate) const fn ioctl_dev(&self) -> bool {
        self.ioctl_dev
    }

    /// Formats the one-line stderr status that the daemon reads (`sandbox: <writes|full> (<what holds>)`).
    #[must_use]
    pub fn status_line(&self) -> String {
        let mut items = Vec::with_capacity(1 + self.active_scopes.len());
        items.push("files");
        for scope in &self.active_scopes {
            items.push(scope.as_str());
        }
        format!("sandbox: {} ({})", self.mode.as_str(), items.join(", "))
    }
}

/// Why the host cannot enforce the protections required by [`SandboxRules`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum SandboxUnavailableError {
    /// The operating system is not Linux.
    #[error(
        "sandbox is not supported on this system (Landlock requires Linux); set sandbox = \"off\" to run unrestricted"
    )]
    UnsupportedOs,
    /// Linux kernel does not have Landlock built in or enabled.
    #[error(
        "Landlock is not available on this kernel (not enabled or not built in); set sandbox = \"off\" to run unrestricted"
    )]
    NoLandlock,
    /// Linux kernel Landlock ABI is below v3 (`Truncate`/`Refer` missing).
    #[error(
        "kernel Landlock ABI does not support filesystem write restrictions (ABI v3+ required); set sandbox = \"off\" to run unrestricted"
    )]
    MissingWriteSupport,
    /// Kernel lacks read/execute restrictions required by full mode or an execution list.
    #[error(
        "kernel Landlock ABI does not support read/execute restrictions required by these rules; set sandbox = \"off\" to run unrestricted"
    )]
    MissingReadSupport,
}

/// Why applying a [`SandboxPlan`] to the current thread failed.
#[derive(Debug, Error)]
pub enum SandboxApplyError {
    /// Applying Landlock was attempted on a non-Linux system.
    #[error("sandbox is not supported on this system (Landlock requires Linux)")]
    UnsupportedOs,
    /// An executable entry resolves to something other than a regular file.
    #[error("sandbox executable path {path:?} is not a regular file")]
    ExecutableNotFile {
        /// Listed path whose opened inode is not a regular file.
        path: PathBuf,
    },
    /// Opening a rules path failed; missing executable entries also refuse the rules.
    #[error("cannot open sandbox path {path:?}")]
    OpenPath {
        /// Path that failed to open.
        path: PathBuf,
        /// Underlying OS error.
        #[source]
        source: io::Error,
    },
    /// A teammate entry was replaced by a link after it was listed: it is not followed to its target, and the apply
    /// step grants nothing for it.
    #[error("teammate entry {path:?} is a link, not a file or directory")]
    TeammateEntryIsLink {
        /// Entry that is a link at the time it was opened.
        path: PathBuf,
    },
    /// Inspecting an opened sandbox path failed.
    #[error("cannot inspect sandbox path {path:?}")]
    StatPath {
        /// Path whose file descriptor failed `fstat`.
        path: PathBuf,
        /// Underlying OS error.
        #[source]
        source: io::Error,
    },
    /// A writable alias reaches shared build inputs excluded by the rules builder.
    #[error("sandbox path {path:?} resolves to {target:?}, overlapping shared build cache {cache:?}")]
    SharedCache {
        /// Lexical grant from the rules file.
        path: PathBuf,
        /// Target of the descriptor that would receive writable rights.
        target: PathBuf,
        /// Shared cache overlapped by the opened target.
        cache: PathBuf,
    },
    /// A writable alias reaches a directory a CLI writes by default, which a sandboxed run must never write.
    #[error("sandbox path {path:?} resolves to {target:?}, overlapping the CLI's default directory {directory:?}")]
    ProtectedCliDirectory {
        /// Lexical grant from the rules file.
        path: PathBuf,
        /// Target of the descriptor that would receive writable rights.
        target: PathBuf,
        /// Default directory of a CLI overlapped by the opened target.
        directory: PathBuf,
    },
    /// A Landlock ruleset operation failed.
    #[cfg(target_os = "linux")]
    #[error("cannot apply Landlock ruleset")]
    Ruleset {
        /// Underlying `landlock` crate error.
        #[source]
        source: linux::LandlockError,
    },
    /// `restrict_self` reported that the ruleset was not fully enforced.
    #[error("Landlock ruleset was not fully enforced by the kernel; refusing to run unrestricted")]
    NotEnforced,
}

/// Decides which protections hold for `rules` on a host with `support`, or refuses when required protections are
/// missing.
///
/// # Errors
/// [`SandboxUnavailableError`] when the OS is not Linux, Landlock is unavailable, or the kernel lacks the filesystem
/// write, read or execution level required by `rules`.
pub fn decide(rules: &SandboxRules, support: KernelSupport) -> Result<SandboxPlan, SandboxUnavailableError> {
    let caps = match support {
        KernelSupport::UnsupportedOs => return Err(SandboxUnavailableError::UnsupportedOs),
        KernelSupport::NoLandlock => return Err(SandboxUnavailableError::NoLandlock),
        KernelSupport::Landlock(caps) => caps,
    };

    if !caps.fs_write {
        return Err(SandboxUnavailableError::MissingWriteSupport);
    }
    let mode = rules.mode();
    if (mode == SandboxMode::Full || rules.executable().is_some()) && !caps.fs_read {
        return Err(SandboxUnavailableError::MissingReadSupport);
    }

    let mut active_scopes = Vec::new();
    for &scope in rules.scopes() {
        let supported = match scope {
            SandboxScope::Signals => caps.scopes.signals,
            SandboxScope::AbstractSockets => caps.scopes.abstract_sockets,
            SandboxScope::UnixPaths => caps.scopes.unix_paths && mode == SandboxMode::Full,
        };
        if supported {
            active_scopes.push(scope);
        }
    }

    Ok(SandboxPlan {
        mode,
        active_scopes,
        ioctl_dev: caps.ioctl_dev,
    })
}

/// Probes the running host's Landlock capabilities without restricting the current process.
#[must_use]
pub fn probe_kernel() -> KernelSupport {
    #[cfg(target_os = "linux")]
    {
        linux::probe_kernel()
    }
    #[cfg(not(target_os = "linux"))]
    {
        KernelSupport::UnsupportedOs
    }
}

/// Applies the Landlock ruleset for `rules` and `plan` to the calling thread.
///
/// Must be called on a single-threaded process before `exec`.
///
/// # Errors
/// [`SandboxApplyError`] if any non-missing path cannot be opened or inspected, if the Landlock ruleset cannot be
/// constructed or enforced, or on a non-Linux system.
pub fn apply(rules: &SandboxRules, plan: &SandboxPlan) -> Result<(), SandboxApplyError> {
    #[cfg(target_os = "linux")]
    {
        linux::apply(rules, plan)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (rules, plan);
        Err(SandboxApplyError::UnsupportedOs)
    }
}

/// Canonicalizes existing ancestors without assuming that a future writable leaf exists.
pub(crate) fn resolved(path: &Path) -> std::io::Result<PathBuf> {
    resolved_with(path, |prefix| std::fs::canonicalize(prefix))
}

/// Resolves ancestors using the supplied canonicalization operation.
fn resolved_with(
    path: &Path,
    mut canonicalize: impl FnMut(&Path) -> std::io::Result<PathBuf>,
) -> std::io::Result<PathBuf> {
    /// Bounds retries when an entry appears between canonicalization and metadata.
    const MAX_ATTEMPTS: u8 = 3;
    let mut prefix = path.to_owned();
    let mut suffix = Vec::new();
    let mut retries = 1..MAX_ATTEMPTS;
    loop {
        match canonicalize(&prefix) {
            Ok(mut parent) => {
                parent.extend(suffix.into_iter().rev());
                return Ok(parent);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                match std::fs::symlink_metadata(&prefix) {
                    Ok(entry) if !entry.file_type().is_symlink() && retries.next().is_some() => continue,
                    Ok(_) => return Err(error),
                    Err(missing) if missing.kind() == std::io::ErrorKind::NotFound => {}
                    Err(other) => return Err(other),
                }
                retries = 1..MAX_ATTEMPTS;
                suffix.push(prefix.file_name().ok_or(error)?.to_owned());
                if !prefix.pop() {
                    return Err(std::io::Error::other("place has no existing ancestor"));
                }
            }
            Err(error) => return Err(error),
        }
    }
}
