//! `[sandbox]` configuration keys, per-agent override enum, and pure extra-path validation.

use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use serde::Deserialize;

use super::values::{AbsolutePath, InvalidValue, ValueRule, check_text, refuse};

/// Longest sandbox path, in bytes: Linux's `PATH_MAX`.
const MAX_SANDBOX_PATH_LEN: usize = 4096;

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

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text {
            "off" => Ok(Self::Off),
            "writes" => Ok(Self::Writes),
            "full" => Ok(Self::Full),
            _ => Err(InvalidSandboxMode { value: text.to_owned() }),
        }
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
        if self.0 == "~" {
            return Ok(home.clone());
        }
        if let Some(rest) = self.0.strip_prefix("~/") {
            let base = home
                .as_path()
                .to_str()
                .ok_or_else(|| refuse("sandbox path", &self.0, ValueRule::NotAbsolute))?;
            let joined = if rest.is_empty() {
                base.to_owned()
            } else if base == "/" {
                format!("/{rest}")
            } else {
                format!("{}/{rest}", base.trim_end_matches('/'))
            };
            return AbsolutePath::from_str(&joined);
        }
        AbsolutePath::from_str(&self.0)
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
        check_text("sandbox path", text, MAX_SANDBOX_PATH_LEN, |c| c != '\0')?;
        if text.starts_with('/') || text == "~" || text.starts_with("~/") {
            Ok(Self(text.to_owned()))
        } else {
            Err(refuse("sandbox path", text, ValueRule::NotAbsolute))
        }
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
        source: Box<InvalidValue>,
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
        self.mode
    }

    /// Additional writable paths configured under `[sandbox] extra_writable`.
    #[must_use]
    pub fn extra_writable(&self) -> &[SandboxPath] {
        &self.extra_writable
    }

    /// Additional readable paths configured under `[sandbox] extra_readable`.
    #[must_use]
    pub fn extra_readable(&self) -> &[SandboxPath] {
        &self.extra_readable
    }

    /// Checks that every configured extra path resolves and exists according to `exists`.
    ///
    /// # Errors
    /// [`SandboxPathError::Resolve`] if `~` expansion yields an invalid path, or [`SandboxPathError::Missing`] naming
    /// the first path for which `exists` returns `false`.
    pub fn check_extra_paths(
        &self,
        home: &AbsolutePath,
        mut exists: impl FnMut(&Path) -> bool,
    ) -> Result<(), SandboxPathError> {
        check_list(SandboxPathKey::ExtraWritable, &self.extra_writable, home, &mut exists)?;
        check_list(SandboxPathKey::ExtraReadable, &self.extra_readable, home, &mut exists)?;
        Ok(())
    }
}

/// Resolves and checks existence of each entry in one `[sandbox]` path list.
fn check_list(
    key: SandboxPathKey,
    entries: &[SandboxPath],
    home: &AbsolutePath,
    exists: &mut impl FnMut(&Path) -> bool,
) -> Result<(), SandboxPathError> {
    for configured in entries {
        let resolved = configured.resolve(home).map_err(|source| SandboxPathError::Resolve {
            key,
            configured: configured.clone(),
            source: Box::new(source),
        })?;
        if !exists(resolved.as_path()) {
            return Err(SandboxPathError::Missing {
                key,
                path: resolved.as_path().to_path_buf(),
                configured: configured.clone(),
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
