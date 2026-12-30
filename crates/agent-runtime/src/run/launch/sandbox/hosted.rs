//! Rejects writable ancestors of the daemon's protected bus inputs.
use agent_core::config::AbsolutePath;
use std::path::{Path, PathBuf};

use crate::sandbox::resolved;

/// Refuses grants that would reintroduce direct access through a parent directory.
pub(super) fn check_writable(writable: &[AbsolutePath], home: &Path) -> std::io::Result<()> {
    let home = resolve_place(home)?;
    for place in writable {
        let resolved_place = resolve_place(place.as_path())?;
        if ["bus", "bus-host", "sockets"].iter().any(|entry| {
            let protected = home.join(entry);
            protected.starts_with(&resolved_place) || resolved_place.starts_with(&protected)
        }) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!("hosted bus inputs overlap writable place {}", place.as_path().display()),
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;

/// Executables used outside Landlock must not overlap any effective writable grant.
pub(super) fn check_programs(writable: &[AbsolutePath], programs: &[&Path]) -> std::io::Result<()> {
    for program in programs {
        let program = resolve_place(program)?;
        for place in writable {
            let place = resolve_place(place.as_path())?;
            if program.starts_with(&place) || place.starts_with(&program) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    format!("hosted bus executable overlaps writable place {}", place.display()),
                ));
            }
        }
    }
    Ok(())
}

/// Resolution failure retaining the affected path and original I/O cause.
#[derive(Debug, thiserror::Error)]
#[error("cannot resolve hosted sandbox path {path:?}")]
struct ResolveError {
    /// Place or program being checked before launching the run.
    path: PathBuf,
    /// Filesystem failure retained for diagnostics.
    #[source]
    source: std::io::Error,
}

/// Adds the failing place without changing the I/O error kind.
fn resolve_place(path: &Path) -> std::io::Result<PathBuf> {
    resolved(path).map_err(|source| {
        std::io::Error::new(
            source.kind(),
            ResolveError {
                path: path.to_owned(),
                source,
            },
        )
    })
}
