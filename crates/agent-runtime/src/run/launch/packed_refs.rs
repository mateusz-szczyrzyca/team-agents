//! Relocates `<common>/packed-refs` behind a relative symlink into `<common>/packed-refs.d/` so sandboxed git runs
//! can update packed refs while the top level of the git common directory stays read-only (#760).

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

/// Name of git's packed-refs file inside the git common directory.
const PACKED_REFS_FILE: &str = "packed-refs";

/// Name of the writable subdirectory holding the relocated `packed-refs` file and its lockfile.
const PACKED_REFS_DIR: &str = "packed-refs.d";

/// Name of git's own lockfile for `packed-refs`, acquired before copying and swapping the file.
const PACKED_REFS_LOCK: &str = "packed-refs.lock";

/// Relative symlink target stored at `<common>/packed-refs`.
const PACKED_REFS_TARGET: &str = "packed-refs.d/packed-refs";

/// Outcome of preparing `<common>/packed-refs` for a sandboxed run.
///
/// Relocation never aborts a run: any non-ready outcome is logged once and the run proceeds.
#[derive(Debug)]
pub(super) enum PackedRefsOutcome {
    /// `<common>/packed-refs` is now (or was already) the relative symlink `packed-refs.d/packed-refs`.
    Ready,
    /// `<common>/packed-refs.lock` already existed, so nothing was changed.
    Busy,
    /// `<common>/packed-refs` was neither missing, a regular file, nor the expected symlink; nothing was changed.
    Unexpected,
    /// A filesystem operation failed while relocating `packed-refs`.
    Failed {
        /// Short label for the failing filesystem step.
        operation: &'static str,
        /// Underlying OS error.
        source: io::Error,
    },
}

/// RAII guard for `<common>/packed-refs.lock` so the lockfile is removed even if relocation fails mid-way.
struct LockGuard {
    /// Full path to `<common>/packed-refs.lock`.
    path: PathBuf,
    /// Whether the guard still owns the lockfile and must remove it on drop.
    active: bool,
}

impl LockGuard {
    /// Releases the lockfile explicitly and reports any removal error to the caller.
    fn release(mut self) -> Result<(), io::Error> {
        self.active = false;
        fs::remove_file(&self.path)
    }
}

impl Drop for LockGuard {
    fn drop(&mut self) {
        if self.active
            && let Err(error) = fs::remove_file(&self.path)
        {
            // Cannot propagate an error from Drop; log so a stale lockfile is visible in diagnostics.
            tracing::warn!(%error, path = %self.path.display(), "failed to remove packed-refs.lock during cleanup");
        }
    }
}

/// Observed filesystem state of `<common>/packed-refs` before or under `<common>/packed-refs.lock`.
enum PackedRefsState {
    /// Already the expected relative symlink `packed-refs.d/packed-refs`.
    AlreadyRelocated,
    /// A regular file that still needs relocation, with its original permissions.
    RegularFile(fs::Permissions),
    /// No entry exists at `<common>/packed-refs`.
    Missing,
    /// A symlink to another target, a directory, or another unexpected entry type.
    Unexpected,
}

/// Inspects `<common>/packed-refs` without following symlinks.
fn classify_packed_refs(packed_refs: &Path) -> Result<PackedRefsState, PackedRefsOutcome> {
    match fs::symlink_metadata(packed_refs) {
        Ok(meta) => {
            let file_type = meta.file_type();
            if file_type.is_symlink() {
                match fs::read_link(packed_refs) {
                    Ok(target) if target == Path::new(PACKED_REFS_TARGET) => Ok(PackedRefsState::AlreadyRelocated),
                    Ok(_) => Ok(PackedRefsState::Unexpected),
                    Err(source) => Err(PackedRefsOutcome::Failed {
                        operation: "read packed-refs symlink",
                        source,
                    }),
                }
            } else if file_type.is_file() {
                Ok(PackedRefsState::RegularFile(meta.permissions()))
            } else {
                Ok(PackedRefsState::Unexpected)
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(PackedRefsState::Missing),
        Err(source) => Err(PackedRefsOutcome::Failed {
            operation: "inspect packed-refs",
            source,
        }),
    }
}

/// Ensures `<common>/packed-refs` is a relative symlink to `packed-refs.d/packed-refs` so git's lockfile lands inside
/// the writable `packed-refs.d/` directory rather than the read-only `<common>` top level.
pub(super) fn prepare_packed_refs(common: &Path) -> PackedRefsOutcome {
    let packed_refs = common.join(PACKED_REFS_FILE);
    match classify_packed_refs(&packed_refs) {
        Ok(PackedRefsState::AlreadyRelocated) => PackedRefsOutcome::Ready,
        Ok(PackedRefsState::RegularFile(_)) => relocate_regular_file(common, &packed_refs),
        Ok(PackedRefsState::Missing) => create_missing_symlink(common, &packed_refs),
        Ok(PackedRefsState::Unexpected) => PackedRefsOutcome::Unexpected,
        Err(failed) => failed,
    }
}

/// Creates `<common>/packed-refs.d/` and the relative symlink `<common>/packed-refs` when no `packed-refs` exists yet.
fn create_missing_symlink(common: &Path, packed_refs: &Path) -> PackedRefsOutcome {
    let dir = common.join(PACKED_REFS_DIR);
    if let Err(source) = fs::create_dir_all(&dir) {
        return PackedRefsOutcome::Failed {
            operation: "create packed-refs.d",
            source,
        };
    }
    match symlink(PACKED_REFS_TARGET, packed_refs) {
        Ok(()) => PackedRefsOutcome::Ready,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => match fs::read_link(packed_refs) {
            Ok(target) if target == Path::new(PACKED_REFS_TARGET) => PackedRefsOutcome::Ready,
            Ok(_) => PackedRefsOutcome::Unexpected,
            Err(source) => PackedRefsOutcome::Failed {
                operation: "inspect raced packed-refs",
                source,
            },
        },
        Err(source) => PackedRefsOutcome::Failed {
            operation: "create packed-refs symlink",
            source,
        },
    }
}

/// Relocates a regular `<common>/packed-refs` file under git's `packed-refs.lock` into `<common>/packed-refs.d/`.
fn relocate_regular_file(common: &Path, packed_refs: &Path) -> PackedRefsOutcome {
    let lock_path = common.join(PACKED_REFS_LOCK);
    let _lock_file = match OpenOptions::new().write(true).create_new(true).open(&lock_path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => return PackedRefsOutcome::Busy,
        Err(source) => {
            return PackedRefsOutcome::Failed {
                operation: "create packed-refs.lock",
                source,
            };
        }
    };
    let lock = LockGuard {
        path: lock_path,
        active: true,
    };

    // Re-check under the lock: another launcher may have relocated packed-refs and released
    // common/packed-refs.lock between the initial lstat and acquiring the lock above.
    let permissions = match classify_packed_refs(packed_refs) {
        Ok(PackedRefsState::AlreadyRelocated) => return release_lock(lock, PackedRefsOutcome::Ready),
        Ok(PackedRefsState::Missing) => {
            let outcome = create_missing_symlink(common, packed_refs);
            return release_lock(lock, outcome);
        }
        Ok(PackedRefsState::Unexpected) => return release_lock(lock, PackedRefsOutcome::Unexpected),
        Ok(PackedRefsState::RegularFile(permissions)) => permissions,
        Err(failed) => return failed,
    };

    let dir = common.join(PACKED_REFS_DIR);
    if let Err(source) = fs::create_dir_all(&dir) {
        return PackedRefsOutcome::Failed {
            operation: "create packed-refs.d",
            source,
        };
    }

    let bytes = match fs::read(packed_refs) {
        Ok(bytes) => bytes,
        Err(source) => {
            return PackedRefsOutcome::Failed {
                operation: "read packed-refs",
                source,
            };
        }
    };

    if let Err(outcome) = write_target_atomically(&dir, &bytes, permissions) {
        return outcome;
    }

    if let Err(outcome) = swap_symlink_atomically(common, packed_refs) {
        return outcome;
    }

    release_lock(lock, PackedRefsOutcome::Ready)
}

/// Releases `lock` and returns `outcome`, reporting lock removal failure only when `outcome` was not already `Failed`.
fn release_lock(lock: LockGuard, outcome: PackedRefsOutcome) -> PackedRefsOutcome {
    if matches!(outcome, PackedRefsOutcome::Failed { .. }) {
        return outcome;
    }
    if let Err(source) = lock.release() {
        return PackedRefsOutcome::Failed {
            operation: "remove packed-refs.lock",
            source,
        };
    }
    outcome
}

/// Writes `bytes` to a temporary file inside `dir`, applies `permissions`, syncs it to disk, and renames it to
/// `dir/packed-refs`.
fn write_target_atomically(dir: &Path, bytes: &[u8], permissions: fs::Permissions) -> Result<(), PackedRefsOutcome> {
    let mut temp = tempfile::NamedTempFile::new_in(dir).map_err(|source| PackedRefsOutcome::Failed {
        operation: "create temp packed-refs",
        source,
    })?;
    temp.write_all(bytes).map_err(|source| PackedRefsOutcome::Failed {
        operation: "write temp packed-refs",
        source,
    })?;
    temp.as_file()
        .set_permissions(permissions)
        .map_err(|source| PackedRefsOutcome::Failed {
            operation: "set temp packed-refs permissions",
            source,
        })?;
    temp.as_file().sync_all().map_err(|source| PackedRefsOutcome::Failed {
        operation: "sync temp packed-refs",
        source,
    })?;
    temp.persist(dir.join(PACKED_REFS_FILE))
        .map_err(|err| PackedRefsOutcome::Failed {
            operation: "rename temp packed-refs",
            source: err.error,
        })?;
    Ok(())
}

/// Creates a temporary relative symlink in `common` and atomically renames it over `packed_refs`.
fn swap_symlink_atomically(common: &Path, packed_refs: &Path) -> Result<(), PackedRefsOutcome> {
    let tmp_link = common.join(format!("packed-refs.relocate.{}.tmp", std::process::id()));
    match fs::remove_file(&tmp_link) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(source) => {
            return Err(PackedRefsOutcome::Failed {
                operation: "remove stale temp symlink",
                source,
            });
        }
    }
    symlink(PACKED_REFS_TARGET, &tmp_link).map_err(|source| PackedRefsOutcome::Failed {
        operation: "create temp packed-refs symlink",
        source,
    })?;
    if let Err(source) = fs::rename(&tmp_link, packed_refs) {
        if let Err(cleanup_error) = fs::remove_file(&tmp_link) {
            // Preserve the primary rename error while logging the failed cleanup of the temp symlink.
            tracing::warn!(%cleanup_error, path = %tmp_link.display(), "failed to remove temp packed-refs symlink");
        }
        return Err(PackedRefsOutcome::Failed {
            operation: "replace packed-refs with symlink",
            source,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests;
