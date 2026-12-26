//! Linux-specific Landlock probe and ruleset application.

use std::io;
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::path::{Path, PathBuf};

use agent_core::config::AbsolutePath;
use landlock::{
    ABI, AccessFs, BitFlags, CompatLevel, Compatible, PathBeneath, PathFd, PathFdError, Ruleset, RulesetAttr,
    RulesetCreated, RulesetCreatedAttr, RulesetStatus, Scope,
};
use rustix::fs::{FileType, Mode, OFlags, Stat, fstat, open};
use rustix::io::Errno;
use thiserror::Error;

use super::{
    KernelSupport, LandlockCapabilities, SandboxApplyError, SandboxMode, SandboxPlan, SandboxRules, SandboxScope,
    SupportedScopes,
};

/// Opaque wrapper around [`landlock::RulesetError`] so `landlock` types stay internal while preserving the cause chain.
#[derive(Debug, Error)]
#[error(transparent)]
pub struct LandlockError(#[from] pub(crate) landlock::RulesetError);

/// Which permission list supplies a path entry in `sandbox-rules.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum EntryKind {
    /// A socket that grants connection permission only.
    Connectable,
    /// Entry from `writable`.
    Writable,
    /// Entry from `writable_no_remove`.
    WritableNoRemove,
    /// Entry from `readable`.
    Readable,
    /// An exact file from `executable`.
    Executable,
}

/// Whether the opened inode for a `PathBeneath` rule is a directory or a non-directory file (regular file, socket,
/// device, etc.).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum InodeKind {
    /// Directory inode.
    Directory,
    /// Non-directory inode (regular file, UNIX socket, device node, etc.).
    File,
}

/// Computes the exact Landlock filesystem rights granted to one `PathBeneath` entry.
///
/// Connect-only entries grant exactly `AccessFs::ResolveUnix` when pathname socket restrictions are active.
/// In `full`, writable entries and non-directory readable entries also receive it; readable directories do not.
pub(super) fn entry_access(plan: &SandboxPlan, kind: EntryKind, target: InodeKind) -> BitFlags<AccessFs> {
    let mut write_rights = AccessFs::from_write(ABI::V3);
    if plan.ioctl_dev() {
        write_rights |= AccessFs::IoctlDev;
    }
    let read_rights = AccessFs::from_read(ABI::V3);
    let unix_paths = plan.has_scope(SandboxScope::UnixPaths);

    let mut access = match (plan.mode(), kind) {
        (_, EntryKind::Executable) => AccessFs::Execute.into(),
        (_, EntryKind::Connectable) => {
            if unix_paths {
                AccessFs::ResolveUnix.into()
            } else {
                BitFlags::empty()
            }
        }
        (SandboxMode::Writes, EntryKind::Writable | EntryKind::WritableNoRemove) => write_rights,
        (SandboxMode::Writes, EntryKind::Readable) => BitFlags::empty(),
        (SandboxMode::Full, EntryKind::Writable | EntryKind::WritableNoRemove) => {
            let mut rights = write_rights | read_rights;
            if unix_paths {
                rights |= AccessFs::ResolveUnix;
            }
            rights
        }
        (SandboxMode::Full, EntryKind::Readable) => {
            let mut rights = read_rights;
            if unix_paths && target == InodeKind::File {
                rights |= AccessFs::ResolveUnix;
            }
            rights
        }
    };

    if kind == EntryKind::WritableNoRemove {
        access.remove(AccessFs::Execute | AccessFs::RemoveFile | AccessFs::RemoveDir);
    }
    if target == InodeKind::File {
        access &= AccessFs::from_file(ABI::V10);
    }
    access
}

/// Rules and kernel plan shared by every path grant, including teammate entries.
#[derive(Debug)]
struct GrantPolicy<'a> {
    /// Selected filesystem mode and supported scopes.
    plan: &'a SandboxPlan,
    /// Validated execution policy and run-owned CLI places.
    rules: &'a SandboxRules,
}

impl GrantPolicy<'_> {
    /// Narrows legacy grants so an execution list cannot be bypassed through another entry.
    fn access(&self, kind: EntryKind, target: InodeKind) -> BitFlags<AccessFs> {
        let mut access = entry_access(self.plan, kind, target);
        if self.rules.executable().is_some() && kind != EntryKind::Executable {
            access.remove(AccessFs::Execute);
        }
        access
    }
}

/// Probes whether the running kernel supports every filesystem access right in `access`.
fn supports_fs(access: BitFlags<AccessFs>) -> bool {
    Ruleset::default()
        .set_compatibility(CompatLevel::HardRequirement)
        .handle_access(access)
        .is_ok()
}

/// Probes whether the running kernel supports `scope`.
fn supports_scope(scope: Scope) -> bool {
    Ruleset::default()
        .set_compatibility(CompatLevel::HardRequirement)
        .scope(scope)
        .is_ok()
}

/// Probes the running Linux kernel's Landlock ABI without restricting the process.
pub(crate) fn probe_kernel() -> KernelSupport {
    let fs_read = supports_fs(AccessFs::from_read(ABI::V1));
    if !fs_read {
        return KernelSupport::NoLandlock;
    }
    KernelSupport::Landlock(LandlockCapabilities {
        // ABI v3 is the minimum for writing: earlier ABIs lack `Refer` (v2) and `Truncate` (v3).
        fs_write: supports_fs(AccessFs::from_write(ABI::V3)),
        fs_read,
        ioctl_dev: supports_fs(AccessFs::IoctlDev.into()),
        scopes: SupportedScopes {
            signals: supports_scope(Scope::Signal),
            abstract_sockets: supports_scope(Scope::AbstractUnixSocket),
            unix_paths: supports_fs(AccessFs::ResolveUnix.into()),
        },
    })
}

/// Checks a writable grant against the places a run must never write, through the opened inode Landlock grants.
///
/// The rules name the lexical path of a grant, and Landlock follows its links, so a link can lead to a protected place
/// that the lexical rules do not show: the check uses the descriptor that receives the rights. `own` names the run's own
/// CLI state, which the run may write although it is a protected CLI directory.
fn check_writable_grant(
    path: &Path,
    fd: &PathFd,
    metadata: &Stat,
    own: &[AbsolutePath],
) -> Result<(), SandboxApplyError> {
    let Some(home) = std::env::var_os("HOME") else {
        // The daemon already requires HOME; standalone rules without it have no home-cache policy.
        return Ok(());
    };
    let home = Path::new(&home);
    check_shared_caches(home, path, fd, metadata)?;
    check_protected_cli_places_except(home, path, fd, metadata, own)
}

/// A place that a writable grant reaches, with the target of the descriptor that would receive the rights.
struct ReachedPlace {
    /// Target of the descriptor that would receive writable rights.
    target: PathBuf,
    /// Listed place that the target reaches.
    place: PathBuf,
}

/// Returns the first of `places` that the opened descriptor reaches: its inode is the place's own, or its target lies
/// inside the place's resolved location or contains it. A place that does not exist has no inode, but its resolved
/// location still counts.
fn reached_place(
    path: &Path,
    fd: &PathFd,
    metadata: &Stat,
    places: &[PathBuf],
) -> Result<Option<ReachedPlace>, SandboxApplyError> {
    let inspect = |source| SandboxApplyError::StatPath {
        path: path.to_owned(),
        source,
    };
    let target = std::fs::read_link(format!("/proc/self/fd/{}", fd.as_fd().as_raw_fd())).map_err(inspect)?;
    for place in places {
        let resolved = super::resolved(place).map_err(inspect)?;
        let same_inode = match rustix::fs::stat(place) {
            Ok(place_metadata) => place_metadata.st_dev == metadata.st_dev && place_metadata.st_ino == metadata.st_ino,
            Err(error) if error == rustix::io::Errno::NOENT => false,
            Err(error) => return Err(inspect(io::Error::from(error))),
        };
        if same_inode || target.starts_with(&resolved) || resolved.starts_with(&target) {
            return Ok(Some(ReachedPlace {
                target,
                place: place.clone(),
            }));
        }
    }
    Ok(None)
}

/// Checks the opened inode of a writable grant against the shared build caches, so swapping a configured alias cannot
/// bypass the check.
fn check_shared_caches(home: &Path, path: &Path, fd: &PathFd, metadata: &Stat) -> Result<(), SandboxApplyError> {
    if agent_core::sandbox::overlaps_shared_build_cache(home, path) {
        // The rules builder filters configured overlaps; trusted task grants may themselves live beneath ~/go.
        return Ok(());
    }
    let caches = agent_core::sandbox::shared_build_caches(home);
    match reached_place(path, fd, metadata, &caches)? {
        None => Ok(()),
        Some(hit) => Err(SandboxApplyError::SharedCache {
            path: path.to_owned(),
            target: hit.target,
            cache: hit.place,
        }),
    }
}

/// Refuses a writable grant that reaches a directory a CLI writes by default (`~/.claude`, `~/.opencode`, ...), by the
/// same inode and resolved-location comparison as [`check_shared_caches`]. The check of a run whose rules name no own CLI
/// state; a run applies [`check_protected_cli_places_except`] with its own.
#[cfg(test)]
fn check_protected_cli_places(home: &Path, path: &Path, fd: &PathFd, metadata: &Stat) -> Result<(), SandboxApplyError> {
    check_protected_cli_places_except(home, path, fd, metadata, &[])
}

/// Refuses a writable grant that reaches a directory a CLI writes by default (`~/.claude`, `~/.opencode`, ...), by the
/// same comparison as [`check_shared_caches`], except the directories named in `own`: the run's own CLI state, such
/// as agy's `~/.gemini` (#875). Every other protected directory is still refused,
/// also when it is reached through a link inside an own directory.
fn check_protected_cli_places_except(
    home: &Path,
    path: &Path,
    fd: &PathFd,
    metadata: &Stat,
    own: &[AbsolutePath],
) -> Result<(), SandboxApplyError> {
    let places: Vec<PathBuf> = agent_core::sandbox::protected_cli_directories(home)
        .into_iter()
        .filter(|place| !own.iter().any(|own| own.as_path() == place.as_path()))
        .collect();
    match reached_place(path, fd, metadata, &places)? {
        None => Ok(()),
        Some(hit) => Err(SandboxApplyError::ProtectedCliDirectory {
            path: path.to_owned(),
            target: hit.target,
            directory: hit.place,
        }),
    }
}

/// Opens a teammate entry without following a link, for the rules of `full` mode. `Ok(None)` when the entry does not
/// exist; a link found in its place is [`SandboxApplyError::TeammateEntryIsLink`].
pub(super) fn open_teammate_entry(path: &Path) -> Result<Option<OwnedFd>, SandboxApplyError> {
    // `O_PATH` gives a descriptor of the entry itself, so a link is seen as a link (`fstat`) instead of being followed.
    let fd = match open(path, OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC, Mode::empty()) {
        Ok(fd) => fd,
        Err(Errno::NOENT) => return Ok(None),
        // `ELOOP` is what `O_NOFOLLOW` reports for a link in some kernels: the same refusal.
        Err(Errno::LOOP) => {
            return Err(SandboxApplyError::TeammateEntryIsLink { path: path.to_owned() });
        }
        Err(errno) => {
            return Err(SandboxApplyError::OpenPath {
                path: path.to_owned(),
                source: io::Error::from(errno),
            });
        }
    };
    let stat = fstat(&fd).map_err(|errno| SandboxApplyError::StatPath {
        path: path.to_owned(),
        source: io::Error::from(errno),
    })?;
    if FileType::from_raw_mode(stat.st_mode) == FileType::Symlink {
        return Err(SandboxApplyError::TeammateEntryIsLink { path: path.to_owned() });
    }
    Ok(Some(fd))
}

/// Adds a rule for a teammate entry opened by [`open_teammate_entry`]. An entry that no longer exists, or that is a
/// link now (a teammate replaced it after the listing), grants nothing and is skipped: a link must not fail the start
/// of another member's run, and the rule it would get is no wider than the absence of one.
fn add_teammate_rule(
    created: RulesetCreated,
    path: &Path,
    policy: &GrantPolicy<'_>,
) -> Result<RulesetCreated, SandboxApplyError> {
    let fd = match open_teammate_entry(path) {
        Ok(Some(fd)) => fd,
        Ok(None) | Err(SandboxApplyError::TeammateEntryIsLink { .. }) => return Ok(created),
        Err(err) => return Err(err),
    };
    let stat = fstat(&fd).map_err(|errno| SandboxApplyError::StatPath {
        path: path.to_owned(),
        source: io::Error::from(errno),
    })?;
    add_beneath(created, fd, &stat, policy, EntryKind::Readable)
}

/// Adds a `PathBeneath` rule, skipping missing non-executable paths and narrowing directory-only rights
/// for non-directory files. Executable entries must resolve to regular files; missing entries refuse the rules.
fn add_path_rule(
    created: RulesetCreated,
    path: &Path,
    policy: &GrantPolicy<'_>,
    kind: EntryKind,
) -> Result<RulesetCreated, SandboxApplyError> {
    let fd = match PathFd::new(path) {
        Ok(fd) => fd,
        // Missing legacy grants grant nothing; listed executable files must exist.
        Err(PathFdError::OpenCall { source, .. })
            if source.kind() == io::ErrorKind::NotFound && kind != EntryKind::Executable =>
        {
            return Ok(created);
        }
        Err(PathFdError::OpenCall { source, .. }) => {
            return Err(SandboxApplyError::OpenPath {
                path: path.to_owned(),
                source,
            });
        }
        Err(other) => {
            return Err(SandboxApplyError::OpenPath {
                path: path.to_owned(),
                source: io::Error::other(other),
            });
        }
    };

    let stat = fstat(&fd).map_err(|errno| SandboxApplyError::StatPath {
        path: path.to_owned(),
        source: io::Error::from(errno),
    })?;
    if matches!(kind, EntryKind::Writable | EntryKind::WritableNoRemove) {
        check_writable_grant(path, &fd, &stat, policy.rules.cli_state())?;
    }
    if kind == EntryKind::Executable && FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
        return Err(SandboxApplyError::ExecutableNotFile { path: path.to_owned() });
    }
    add_beneath(created, fd, &stat, policy, kind)
}

/// Adds the `PathBeneath` rule of an opened grant with the access its kind and type allow, if any.
fn add_beneath<F: AsFd>(
    created: RulesetCreated,
    fd: F,
    stat: &Stat,
    policy: &GrantPolicy<'_>,
    kind: EntryKind,
) -> Result<RulesetCreated, SandboxApplyError> {
    let target = if FileType::from_raw_mode(stat.st_mode) == FileType::Directory {
        InodeKind::Directory
    } else {
        InodeKind::File
    };
    let access = policy.access(kind, target);
    if access.is_empty() {
        return Ok(created);
    }

    created
        .add_rule(PathBeneath::new(fd, access))
        .map_err(|source| SandboxApplyError::Ruleset {
            source: LandlockError(source),
        })
}

/// Applies the Landlock ruleset described by `rules` and `plan` to the calling thread.
pub(crate) fn apply(rules: &SandboxRules, plan: &SandboxPlan) -> Result<(), SandboxApplyError> {
    let policy = GrantPolicy { plan, rules };
    let mut write_rights = AccessFs::from_write(ABI::V3);
    if plan.ioctl_dev() {
        write_rights |= AccessFs::IoctlDev;
    }
    let read_rights = AccessFs::from_read(ABI::V3);

    let mut handled_fs = write_rights;
    if plan.mode() == SandboxMode::Full {
        handled_fs |= read_rights;
    }
    if rules.executable().is_some() {
        handled_fs |= AccessFs::Execute;
    }
    if plan.has_scope(SandboxScope::UnixPaths) {
        handled_fs |= AccessFs::ResolveUnix;
    }

    let mut ruleset = Ruleset::default()
        .set_compatibility(CompatLevel::HardRequirement)
        .handle_access(handled_fs)
        .map_err(|source| SandboxApplyError::Ruleset {
            source: LandlockError(source),
        })?;
    if plan.has_scope(SandboxScope::Signals) {
        ruleset = ruleset
            .scope(Scope::Signal)
            .map_err(|source| SandboxApplyError::Ruleset {
                source: LandlockError(source),
            })?;
    }
    if plan.has_scope(SandboxScope::AbstractSockets) {
        ruleset = ruleset
            .scope(Scope::AbstractUnixSocket)
            .map_err(|source| SandboxApplyError::Ruleset {
                source: LandlockError(source),
            })?;
    }

    let mut created = ruleset.create().map_err(|source| SandboxApplyError::Ruleset {
        source: LandlockError(source),
    })?;

    if let Some(executable) = rules.executable() {
        for path in executable {
            created = add_path_rule(created, path.as_path(), &policy, EntryKind::Executable)?;
        }
    }

    for path in rules.writable() {
        created = add_path_rule(created, path.as_path(), &policy, EntryKind::Writable)?;
    }

    for path in rules.writable_no_remove() {
        created = add_path_rule(created, path.as_path(), &policy, EntryKind::WritableNoRemove)?;
    }

    if let Some(readable) = rules.readable() {
        for path in readable {
            created = if rules.teammate_readable().contains(path) {
                add_teammate_rule(created, path.as_path(), &policy)?
            } else {
                add_path_rule(created, path.as_path(), &policy, EntryKind::Readable)?
            };
        }
    }

    if plan.has_scope(SandboxScope::UnixPaths) {
        for path in rules.connectable() {
            created = add_path_rule(created, path.as_path(), &policy, EntryKind::Connectable)?;
        }
    }

    let status = created.restrict_self().map_err(|source| SandboxApplyError::Ruleset {
        source: LandlockError(source),
    })?;
    if status.ruleset != RulesetStatus::FullyEnforced {
        return Err(SandboxApplyError::NotEnforced);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
