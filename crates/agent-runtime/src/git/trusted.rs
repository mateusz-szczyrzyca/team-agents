//! Git reads bound to an independently recorded, daemon-created worktree identity.
//!
//! The caller must protect the recorded paths and common `info` directory against run writes and
//! replacement before activating this boundary. Creation, persistence and activation belong to part 1.1d.

use std::fs::File;
use std::io::Read;
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};

use agent_core::config::AbsolutePath;
use rustix::fs::{AtFlags, Mode, OFlags, open, openat, statat};

/// Maximum pointer length, matching the path bound used by daemon records.
const POINTER_LIMIT: usize = 4096;
/// One sentinel byte beyond the maximum accepted pointer size.
const POINTER_READ_BOUND: u64 = 4097;
/// Path-only descriptors permit traversal through ancestors the sandbox cannot list.
const DIRECTORY: OFlags = OFlags::PATH
    .union(OFlags::DIRECTORY)
    .union(OFlags::CLOEXEC)
    .union(OFlags::NOFOLLOW);

/// A worktree binding supplied from protected daemon records, never discovered through its `.git`.
#[derive(Debug, Clone)]
pub struct WorktreeGitIdentity {
    /// Expected worktree directory.
    pub(super) worktree: AbsolutePath,
    /// Actual admin directory recorded during worktree creation.
    pub(super) admin: AbsolutePath,
    /// Repository's independently known common directory.
    pub(super) common: AbsolutePath,
}

/// Independently recorded paths used to construct a worktree identity.
#[derive(Debug)]
pub struct WorktreeGitPaths {
    /// Expected worktree directory.
    pub worktree: AbsolutePath,
    /// Admin directory recorded when creating the worktree.
    pub admin: AbsolutePath,
    /// Independently known common Git directory.
    pub common: AbsolutePath,
}

/// A contained Git metadata validation failure.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum BoundaryError {
    /// Metadata inspection could not complete.
    #[error("cannot inspect trusted git metadata {path:?}")]
    Inspect {
        /// Metadata path.
        path: PathBuf,
        /// Inspection failure, including a failed blocking worker.
        source: std::io::Error,
    },
    /// Metadata does not describe the recorded worktree.
    #[error("invalid trusted git metadata {path:?}: {issue:?}")]
    Refused {
        /// Refused metadata path.
        path: PathBuf,
        /// Failed invariant.
        issue: BoundaryIssue,
    },
}

/// The metadata invariant that failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum BoundaryIssue {
    /// A pointer or attributes file was not a regular file.
    NotRegular,
    /// The pointer exceeds its bounded size.
    TooLarge,
    /// A pointer does not have the gitdir format.
    InvalidPointer,
    /// A pointer targets a different admin directory.
    WrongTarget,
    /// A pointer was replaced or edited while a command was running.
    MetadataChanged,
    /// Common attributes can select executable filters.
    AttributesPresent,
    /// Per-worktree configuration can select executable commands.
    WorktreeConfig,
    /// The daemon has no independent worktree identity record.
    MissingRecord,
    /// Recorded paths must be absolute and contain no parent traversal.
    InvalidPath,
}

impl WorktreeGitIdentity {
    /// Binds named paths taken from daemon-controlled creation records.
    #[must_use]
    pub fn from_paths(paths: WorktreeGitPaths) -> Self {
        Self {
            worktree: paths.worktree,
            admin: paths.admin,
            common: paths.common,
        }
    }

    /// Checks the pointer and common attributes without executing Git or following symlinks.
    ///
    /// # Errors
    /// Returns [`BoundaryError`] for inaccessible, redirected, non-regular or oversized metadata.
    pub fn validate(&self) -> Result<(), BoundaryError> {
        let worktree = directory(self.worktree.as_path())?;
        let _admin = directory(self.admin.as_path())?;
        let common = directory(self.common.as_path())?;
        let pointer = self.worktree.as_path().join(".git");
        let file = regular(&worktree, ".git", &pointer)?;
        let mut bytes = Vec::new();
        file.take(POINTER_READ_BOUND)
            .read_to_end(&mut bytes)
            .map_err(|source| inspect(&pointer, source))?;
        if bytes.len() > POINTER_LIMIT {
            return Err(refused(&pointer, BoundaryIssue::TooLarge));
        }
        let line = bytes.strip_suffix(b"\n").unwrap_or(&bytes);
        let target = line
            .strip_prefix(b"gitdir: ")
            .filter(|target| !target.is_empty() && !target.contains(&0) && !target.contains(&b'\n'))
            .ok_or_else(|| refused(&pointer, BoundaryIssue::InvalidPointer))?;
        let target = Path::new(std::ffi::OsStr::from_bytes(target));
        let mut normalized = if target.is_absolute() {
            PathBuf::new()
        } else {
            self.worktree.as_path().to_owned()
        };
        let mut leading_parents = !target.is_absolute();
        for component in target.components() {
            match component {
                Component::RootDir => normalized.push(component),
                Component::Normal(_) => {
                    leading_parents = false;
                    normalized.push(component);
                }
                Component::CurDir => {}
                Component::ParentDir if leading_parents => {
                    if !normalized.pop() {
                        return Err(refused(&pointer, BoundaryIssue::WrongTarget));
                    }
                }
                Component::ParentDir | Component::Prefix(_) => {
                    return Err(refused(&pointer, BoundaryIssue::InvalidPointer));
                }
            }
        }
        if normalized != self.admin.as_path() {
            return Err(refused(&pointer, BoundaryIssue::WrongTarget));
        }
        self.check_attributes(&common)
    }

    /// Even a dangling symlink or an unreadable config can select worktree-specific behaviour.
    ///
    /// # Errors
    /// [`BoundaryError::Refused`] with [`BoundaryIssue::WorktreeConfig`] if the entry exists;
    /// [`BoundaryError::Inspect`] if inspecting it fails.
    pub(super) fn reject_worktree_config(&self) -> Result<(), BoundaryError> {
        let admin = directory(self.admin.as_path())?;
        let path = self.admin.as_path().join("config.worktree");
        match statat(&admin, "config.worktree", AtFlags::SYMLINK_NOFOLLOW) {
            Ok(_) => Err(refused(&path, BoundaryIssue::WorktreeConfig)),
            Err(rustix::io::Errno::NOENT) => Ok(()), // The daemon never creates this optional file.
            Err(source) => Err(inspect(&path, source.into())),
        }
    }

    /// Common attributes override even a pinned attribute source, so only an empty file is safe.
    fn check_attributes(&self, common: &OwnedFd) -> Result<(), BoundaryError> {
        let info_path = self.common.as_path().join("info");
        let info = match openat(common, "info", DIRECTORY, Mode::empty()) {
            Ok(info) => info,
            Err(rustix::io::Errno::NOENT) => return Ok(()), // No common attribute source exists.
            Err(source) => return Err(inspect(&info_path, source.into())),
        };
        let path = info_path.join("attributes");
        let mut file = match regular(&info, "attributes", &path) {
            Ok(file) => file,
            Err(BoundaryError::Inspect { source, .. }) if source.kind() == std::io::ErrorKind::NotFound => {
                return Ok(());
            }
            Err(error) => return Err(error),
        };
        let mut byte = [0];
        if file.read(&mut byte).map_err(|source| inspect(&path, source))? != 0 {
            return Err(refused(&path, BoundaryIssue::AttributesPresent));
        }
        Ok(())
    }
}

/// Opens absolute directory components from the filesystem root without following any symlink.
fn directory(path: &Path) -> Result<OwnedFd, BoundaryError> {
    if path
        .components()
        .any(|part| matches!(part, Component::ParentDir | Component::Prefix(_)))
    {
        return Err(refused(path, BoundaryIssue::InvalidPath));
    }
    let mut fd = open("/", DIRECTORY, Mode::empty()).map_err(|source| inspect(path, source.into()))?;
    for component in path.components() {
        if let Component::Normal(name) = component {
            fd = openat(&fd, name, DIRECTORY, Mode::empty()).map_err(|source| inspect(path, source.into()))?;
        }
    }
    Ok(fd)
}

/// Nonblocking open prevents special-file substitutions from hanging validation.
fn regular(parent: &OwnedFd, name: &str, path: &Path) -> Result<File, BoundaryError> {
    let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
    let file = File::from(openat(parent, name, flags, Mode::empty()).map_err(|source| inspect(path, source.into()))?);
    if !file.metadata().map_err(|source| inspect(path, source))?.is_file() {
        return Err(refused(path, BoundaryIssue::NotRegular));
    }
    Ok(file)
}

/// Attaches the inspected path without discarding the underlying filesystem failure.
fn inspect(path: &Path, source: std::io::Error) -> BoundaryError {
    BoundaryError::Inspect {
        path: path.to_owned(),
        source,
    }
}

/// Identifies a metadata invariant failure.
fn refused(path: &Path, issue: BoundaryIssue) -> BoundaryError {
    BoundaryError::Refused {
        path: path.to_owned(),
        issue,
    }
}

#[cfg(test)]
mod tests;

pub mod reads;
