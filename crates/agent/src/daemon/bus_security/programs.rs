//! Startup executable selection independent of the run's environment.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// Absolute executables selected before exposing a run to its sandbox.
#[cfg_attr(not(test), expect(dead_code, reason = "wired to the hosted bus in part 1.1d"))]
#[derive(Debug, PartialEq, Eq)]
struct BusPrograms {
    /// Daemon's own agent executable.
    agent: PathBuf,
    /// System Git executable.
    git: PathBuf,
    /// System process-group launcher.
    setsid: PathBuf,
}

/// Why an executable could not be selected safely.
#[derive(Debug, thiserror::Error)]
enum ResolveError {
    /// A filesystem lookup failed.
    #[error("cannot inspect executable path {path:?}")]
    Inspect {
        /// Inspected path.
        path: PathBuf,
        /// Filesystem failure.
        source: std::io::Error,
    },
    /// An executable is inside a run-writable directory.
    #[error("executable path is writable by a run: {path:?}")]
    Writable {
        /// Refused executable.
        path: PathBuf,
    },
    /// The candidate is relative, non-regular or not executable.
    #[error("invalid executable path {path:?}")]
    Invalid {
        /// Refused candidate.
        path: PathBuf,
    },
}

/// Resolves daemon and system programs without consulting inherited `PATH`.
#[cfg_attr(not(test), expect(dead_code, reason = "wired to the hosted bus in part 1.1d"))]
fn resolve_programs(agent: &Path, writable: &[PathBuf]) -> Result<BusPrograms, ResolveError> {
    resolve_in(agent, writable, &super::SYSTEM_PATH.map(Path::new))
}

/// Applies the same startup policy to an explicit system-directory list.
fn resolve_in(agent: &Path, writable: &[PathBuf], system: &[&Path]) -> Result<BusPrograms, ResolveError> {
    if !agent.is_absolute() {
        return Err(ResolveError::Invalid { path: agent.to_owned() });
    }
    let roots = writable
        .iter()
        .map(|path| canonical(path))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(BusPrograms {
        agent: executable(agent, &roots)?,
        git: system_program("git", system, &roots)?,
        setsid: system_program("setsid", system, &roots)?,
    })
}

/// Keeps lookup failures attached to the path being inspected.
fn canonical(path: &Path) -> Result<PathBuf, ResolveError> {
    path.canonicalize().map_err(|source| ResolveError::Inspect {
        path: path.to_owned(),
        source,
    })
}

/// Checks both the selected name and its resolved target against writable roots.
fn executable(path: &Path, roots: &[PathBuf]) -> Result<PathBuf, ResolveError> {
    if !path.is_absolute() {
        return Err(ResolveError::Invalid { path: path.to_owned() });
    }
    let resolved = canonical(path)?;
    if roots
        .iter()
        .any(|root| path.starts_with(root) || resolved.starts_with(root))
    {
        return Err(ResolveError::Writable { path: resolved });
    }
    let metadata = resolved.metadata().map_err(|source| ResolveError::Inspect {
        path: resolved.clone(),
        source,
    })?;
    if !metadata.is_file() || metadata.permissions().mode() & 0o111 == 0 {
        return Err(ResolveError::Invalid { path: resolved });
    }
    Ok(resolved)
}

/// Only absent names permit searching the next fixed system directory.
fn system_program(name: &str, system: &[&Path], roots: &[PathBuf]) -> Result<PathBuf, ResolveError> {
    let mut missing = None;
    for directory in system {
        let path = directory.join(name);
        match path.symlink_metadata() {
            Ok(_) => return executable(&path, roots),
            Err(source) if source.kind() == std::io::ErrorKind::NotFound => {
                missing = Some(ResolveError::Inspect { path, source });
            }
            Err(source) => return Err(ResolveError::Inspect { path, source }),
        }
    }
    Err(missing.unwrap_or_else(|| ResolveError::Invalid {
        path: PathBuf::from(name),
    }))
}

#[cfg(test)]
mod tests;
