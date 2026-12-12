//! Git reads bound to an independently recorded, daemon-created worktree identity.
//!
//! The caller must protect the recorded paths and common `info` directory against run writes and
//! replacement before activating this boundary. Creation, persistence and activation belong to part 1.1d.

use std::fs::File;
use std::io::Read;
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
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
    #[error("invalid trusted git metadata {path:?}: {}", .issue.label())]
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

impl BoundaryIssue {
    /// Human-readable label recorded in `git_boundary_refused` logs and task failures.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::NotRegular => "not regular",
            Self::TooLarge => "too large",
            Self::InvalidPointer => "invalid pointer",
            Self::WrongTarget => "wrong target",
            Self::MetadataChanged => "metadata changed",
            Self::AttributesPresent => "attributes present",
            Self::WorktreeConfig => "worktree config",
            Self::MissingRecord => "missing record",
            Self::InvalidPath => "invalid path",
        }
    }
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
        let pointer = pointer_snapshot(&worktree, ".git", self.worktree.as_path())?;
        self.check_pointer(&pointer)?;
        self.check_attributes(&common)
    }

    /// Captures validated pointers for a single bound command; this does not exclude concurrent writers.
    pub(super) fn command_metadata(&self) -> Result<MetadataSnapshot, BoundaryError> {
        let worktree = directory(self.worktree.as_path())?;
        let admin = directory(self.admin.as_path())?;
        let common_dir = directory(self.common.as_path())?;
        let pointer = pointer_snapshot(&worktree, ".git", self.worktree.as_path())?;
        self.check_pointer(&pointer)?;
        self.check_attributes(&common_dir)?;
        self.reject_worktree_config(&admin)?;
        let common = pointer_snapshot(&admin, "commondir", self.admin.as_path())?;
        let reverse = pointer_snapshot(&admin, "gitdir", self.admin.as_path())?;
        check_target(
            pointer_target(&common)?,
            self.admin.as_path(),
            self.common.as_path(),
            &common.path,
        )?;
        check_target(
            pointer_target(&reverse)?,
            self.admin.as_path(),
            &self.worktree.as_path().join(".git"),
            &reverse.path,
        )?;
        Ok(MetadataSnapshot {
            files: [pointer, common, reverse],
        })
    }

    /// Validates the captured bytes so the checked pointer and command snapshot agree.
    fn check_pointer(&self, pointer: &PointerSnapshot) -> Result<(), BoundaryError> {
        let target = pointer_target(pointer)?
            .strip_prefix(b"gitdir: ")
            .filter(|target| !target.is_empty())
            .ok_or_else(|| refused(&pointer.path, BoundaryIssue::InvalidPointer))?;
        check_target(target, self.worktree.as_path(), self.admin.as_path(), &pointer.path)
    }

    /// Even a dangling symlink or an unreadable config can select worktree-specific behaviour.
    ///
    /// # Errors
    /// [`BoundaryError::Refused`] with [`BoundaryIssue::WorktreeConfig`] if the entry exists;
    /// [`BoundaryError::Inspect`] if inspecting it fails.
    fn reject_worktree_config(&self, admin: &OwnedFd) -> Result<(), BoundaryError> {
        let path = self.admin.as_path().join("config.worktree");
        match statat(admin, "config.worktree", AtFlags::SYMLINK_NOFOLLOW) {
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

/// The three pointer files inspected on both sides of a command.
#[derive(Debug)]
pub(super) struct MetadataSnapshot {
    /// Worktree pointer, common pointer and reverse worktree pointer, in that order.
    files: [PointerSnapshot; 3],
}

impl MetadataSnapshot {
    /// Refuses a result if any pointer was edited or replaced during execution.
    pub(super) fn check_unchanged(&self, after: &Self) -> Result<(), BoundaryError> {
        for (before, after) in self.files.iter().zip(&after.files) {
            if before != after {
                return Err(refused(&before.path, BoundaryIssue::MetadataChanged));
            }
        }
        Ok(())
    }
}

/// Bounded contents and filesystem identity of one regular metadata pointer.
#[derive(Debug, PartialEq, Eq)]
struct PointerSnapshot {
    /// Metadata file, including the task worktree or admin directory in its path.
    path: PathBuf,
    /// At most `POINTER_LIMIT` bytes of pointer contents.
    bytes: Vec<u8>,
    /// Device, inode, modification time and change time (seconds and nanoseconds).
    identity: (u64, u64, i64, i64, i64, i64),
}

/// Reads only a bounded regular file through a no-follow parent descriptor.
fn pointer_snapshot(parent: &OwnedFd, name: &str, base: &Path) -> Result<PointerSnapshot, BoundaryError> {
    let path = base.join(name);
    let file = regular(parent, name, &path)?;
    let metadata = file.metadata().map_err(|source| inspect(&path, source))?;
    let mut bytes = Vec::new();
    file.take(POINTER_READ_BOUND)
        .read_to_end(&mut bytes)
        .map_err(|source| inspect(&path, source))?;
    if bytes.len() > POINTER_LIMIT {
        return Err(refused(&path, BoundaryIssue::TooLarge));
    }
    Ok(PointerSnapshot {
        path,
        bytes,
        identity: (
            metadata.dev(),
            metadata.ino(),
            metadata.mtime(),
            metadata.mtime_nsec(),
            metadata.ctime(),
            metadata.ctime_nsec(),
        ),
    })
}

/// Git's admin pointers hold one nonempty path, with an optional final newline.
fn pointer_target(snapshot: &PointerSnapshot) -> Result<&[u8], BoundaryError> {
    let bytes = snapshot.bytes.strip_suffix(b"\n").unwrap_or(&snapshot.bytes);
    if bytes.is_empty() || bytes.contains(&0) || bytes.contains(&b'\n') {
        return Err(refused(&snapshot.path, BoundaryIssue::InvalidPointer));
    }
    Ok(bytes)
}

/// Resolves only leading parent traversal, excluding ambiguous symlink/parent combinations.
fn check_target(target: &[u8], base: &Path, expected: &Path, pointer: &Path) -> Result<(), BoundaryError> {
    let target = Path::new(std::ffi::OsStr::from_bytes(target));
    let mut normalized = if target.is_absolute() {
        PathBuf::new()
    } else {
        base.to_owned()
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
                    return Err(refused(pointer, BoundaryIssue::WrongTarget));
                }
            }
            Component::ParentDir | Component::Prefix(_) => {
                return Err(refused(pointer, BoundaryIssue::InvalidPointer));
            }
        }
    }
    if normalized != expected {
        return Err(refused(pointer, BoundaryIssue::WrongTarget));
    }
    Ok(())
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
