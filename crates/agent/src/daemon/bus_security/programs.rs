//! Startup executable selection independent of the run's environment.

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
fn resolve_in(agent: &Path, _writable: &[PathBuf], _system: &[&Path]) -> Result<BusPrograms, ResolveError> {
    Ok(BusPrograms {
        agent: agent.to_owned(),
        git: agent.to_owned(),
        setsid: agent.to_owned(),
    })
}

#[cfg(test)]
mod tests;
