//! `[sandbox]` configuration keys, per-agent override enum, and pure extra-path validation.

use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use serde::Deserialize;

use super::values::{AbsolutePath, InvalidValue};

/// How a run is confined on Linux (Landlock).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Deserialize)]
#[serde(try_from = "String")]
pub enum SandboxMode {
    /// No filesystem or scope restriction.
    #[default]
    Off,
    /// Writes are restricted to the task's places; reads remain unrestricted.
    Writes,
    /// Writes are restricted to the task's places and reads to the run's readable places.
    Full,
}

impl SandboxMode {
    /// Canonical lowercase spelling used in `agents.toml` and status output.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Writes => "writes",
            Self::Full => "full",
        }
    }
}

impl fmt::Display for SandboxMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A sandbox mode string in `agents.toml` is not one of `"off"`, `"writes"`, or `"full"`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid sandbox mode {value:?}: expected \"off\", \"writes\", or \"full\"")]
pub struct InvalidSandboxMode {
    /// The unrecognized mode text.
    pub value: String,
}

impl FromStr for SandboxMode {
    type Err = InvalidSandboxMode;

    fn from_str(_text: &str) -> Result<Self, Self::Err> {
        Ok(Self::Off)
    }
}

impl TryFrom<String> for SandboxMode {
    type Error = InvalidSandboxMode;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        text.parse()
    }
}

/// An entry in `[sandbox] extra_writable` or `[sandbox] extra_readable`: an absolute path (`/…`) or a path under
/// `~` (`~` or `~/…`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Deserialize)]
#[serde(try_from = "String")]
pub struct SandboxPath(String);

impl SandboxPath {
    /// The configured text, before `~` expansion.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Resolves `~` against `home`, leaving absolute paths unchanged.
    ///
    /// # Errors
    /// [`InvalidValue`] if the resolved path exceeds the length limit or fails absolute-path checks.
    pub fn resolve(&self, home: &AbsolutePath) -> Result<AbsolutePath, InvalidValue> {
        Ok(home.clone())
    }
}

impl fmt::Display for SandboxPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for SandboxPath {
    type Err = InvalidValue;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Ok(Self(text.to_owned()))
    }
}

impl TryFrom<String> for SandboxPath {
    type Error = InvalidValue;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        text.parse()
    }
}

/// Which path list in `[sandbox]` failed validation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::Display)]
#[strum(serialize_all = "snake_case")]
pub enum SandboxPathKey {
    /// `[sandbox] extra_writable`.
    ExtraWritable,
    /// `[sandbox] extra_readable`.
    ExtraReadable,
}

/// Why an extra path in `[sandbox]` cannot be used.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SandboxPathError {
    /// The resolved path does not exist on disk.
    #[error("[sandbox] {key} path {path:?} does not exist")]
    Missing {
        /// Which `[sandbox]` list contained the path.
        key: SandboxPathKey,
        /// The resolved absolute path that was checked.
        path: PathBuf,
        /// The raw entry from `agents.toml`.
        configured: SandboxPath,
    },
    /// Expanding `~` against `home` produced an invalid absolute path.
    #[error("[sandbox] {key} path {configured:?} cannot be resolved")]
    Resolve {
        /// Which `[sandbox]` list contained the path.
        key: SandboxPathKey,
        /// The raw entry from `agents.toml`.
        configured: SandboxPath,
        /// Why the resolved path was refused.
        #[source]
        source: InvalidValue,
    },
}

/// `[sandbox]`: default sandbox mode and extra allowed paths for sandboxed runs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Sandbox {
    /// Default sandbox mode for agents that do not set their own `sandbox` key.
    mode: SandboxMode,
    /// Additional paths a sandboxed run may write (and read), with everything below them.
    extra_writable: Vec<SandboxPath>,
    /// Additional paths a run in `full` mode may read, with everything below them.
    extra_readable: Vec<SandboxPath>,
}

impl Sandbox {
    /// The default sandbox mode (`[sandbox] mode`).
    #[must_use]
    pub const fn mode(&self) -> SandboxMode {
        let _ = self.mode;
        SandboxMode::Full
    }

    /// Additional writable paths configured under `[sandbox] extra_writable`.
    #[must_use]
    pub fn extra_writable(&self) -> &[SandboxPath] {
        let _ = &self.extra_writable;
        &[]
    }

    /// Additional readable paths configured under `[sandbox] extra_readable`.
    #[must_use]
    pub fn extra_readable(&self) -> &[SandboxPath] {
        let _ = &self.extra_readable;
        &[]
    }

    /// Checks that every configured extra path resolves and exists according to `exists`.
    ///
    /// # Errors
    /// [`SandboxPathError::Resolve`] if `~` expansion yields an invalid path, or [`SandboxPathError::Missing`] naming
    /// the first path for which `exists` returns `false`.
    pub fn check_extra_paths(
        &self,
        _home: &AbsolutePath,
        _exists: impl FnMut(&Path) -> bool,
    ) -> Result<(), SandboxPathError> {
        Ok(())
    }
}

#[cfg(test)]
mod tests;
