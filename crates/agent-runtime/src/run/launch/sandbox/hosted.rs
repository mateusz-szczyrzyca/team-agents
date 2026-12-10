//! Rejects writable ancestors of the daemon's protected bus inputs.
use agent_core::config::AbsolutePath;
use std::path::{Path, PathBuf};

/// Refuses grants that would reintroduce direct access through a parent directory.
pub(super) fn check_writable(writable: &[AbsolutePath], home: &Path) -> std::io::Result<()> {
    let home = resolved(home)?;
    for place in writable {
        let resolved_place = resolved(place.as_path())?;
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

/// Canonicalizes existing ancestors without assuming that a future writable leaf exists.
fn resolved(path: &Path) -> std::io::Result<PathBuf> {
    let mut prefix = path.to_owned();
    let mut suffix = Vec::new();
    loop {
        match std::fs::canonicalize(&prefix) {
            Ok(mut parent) => {
                parent.extend(suffix.into_iter().rev());
                return Ok(parent);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                match std::fs::symlink_metadata(&prefix) {
                    Ok(_) => return Err(error),
                    Err(missing) if missing.kind() == std::io::ErrorKind::NotFound => {}
                    Err(other) => return Err(other),
                }
                suffix.push(prefix.file_name().ok_or(error)?.to_owned());
                if !prefix.pop() {
                    return Err(std::io::Error::other("place has no existing ancestor"));
                }
            }
            Err(error) => return Err(error),
        }
    }
}

#[cfg(test)]
mod tests;

/// Executables used outside Landlock must not overlap any effective writable grant.
pub(super) fn check_programs(writable: &[AbsolutePath], programs: &[&Path]) -> std::io::Result<()> {
    for program in programs {
        let program = resolved(program)?;
        for place in writable {
            let place = resolved(place.as_path())?;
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
