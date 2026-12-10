//! Linux-specific Landlock probe and ruleset application.

use std::io;
use std::path::Path;

use landlock::{
    ABI, AccessFs, BitFlags, CompatLevel, Compatible, PathBeneath, PathFd, PathFdError, Ruleset, RulesetAttr,
    RulesetCreated, RulesetCreatedAttr, RulesetStatus, Scope,
};
use rustix::fs::{FileType, fstat};
use thiserror::Error;

use super::{
    KernelSupport, LandlockCapabilities, SandboxApplyError, SandboxMode, SandboxPlan, SandboxRules, SandboxScope,
    SupportedScopes,
};

/// Opaque wrapper around [`landlock::RulesetError`] so `landlock` types stay internal while preserving the cause chain.
#[derive(Debug, Error)]
#[error(transparent)]
pub struct LandlockError(#[from] pub(crate) landlock::RulesetError);

/// Whether a path entry comes from `writable` or `readable` in `sandbox-rules.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum EntryKind {
    /// A socket that grants connection permission only.
    Connectable,
    /// Entry from `writable`.
    Writable,
    /// Entry from `readable`.
    Readable,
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
/// `AccessFs::ResolveUnix` is granted only to `writable` entries and to non-directory `readable` entries (an
/// explicitly listed socket file such as `agent.sock`), never to a `readable` directory (such as `/run`).
pub(super) fn entry_access(plan: &SandboxPlan, kind: EntryKind, target: InodeKind) -> BitFlags<AccessFs> {
    let mut write_rights = AccessFs::from_write(ABI::V3);
    if plan.ioctl_dev() {
        write_rights |= AccessFs::IoctlDev;
    }
    let read_rights = AccessFs::from_read(ABI::V3);
    let unix_paths = plan.has_scope(SandboxScope::UnixPaths);

    let mut access = match (plan.mode(), kind) {
        (_, EntryKind::Connectable) => {
            if unix_paths {
                AccessFs::ResolveUnix.into()
            } else {
                BitFlags::empty()
            }
        }
        (SandboxMode::Writes, EntryKind::Writable) => write_rights,
        (SandboxMode::Writes, EntryKind::Readable) => BitFlags::empty(),
        (SandboxMode::Full, EntryKind::Writable) => {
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

    if target == InodeKind::File {
        access &= AccessFs::from_file(ABI::V10);
    }
    access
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

/// Adds a single `PathBeneath` rule to `created`, skipping paths that do not exist and narrowing directory-only rights
/// for non-directory files so `HardRequirement` never fails on files such as `/dev/null` or `~/.claude.json`.
fn add_path_rule(
    created: RulesetCreated,
    path: &Path,
    plan: &SandboxPlan,
    kind: EntryKind,
) -> Result<RulesetCreated, SandboxApplyError> {
    let fd = match PathFd::new(path) {
        Ok(fd) => fd,
        // A path that does not exist has no inode to grant Landlock access to; skipping it grants nothing.
        Err(PathFdError::OpenCall { source, .. }) if source.kind() == io::ErrorKind::NotFound => {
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
    let target = if FileType::from_raw_mode(stat.st_mode) == FileType::Directory {
        InodeKind::Directory
    } else {
        InodeKind::File
    };
    let access = entry_access(plan, kind, target);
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
    let mut write_rights = AccessFs::from_write(ABI::V3);
    if plan.ioctl_dev() {
        write_rights |= AccessFs::IoctlDev;
    }
    let read_rights = AccessFs::from_read(ABI::V3);

    let mut handled_fs = write_rights;
    if plan.mode() == SandboxMode::Full {
        handled_fs |= read_rights;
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

    for path in rules.writable() {
        created = add_path_rule(created, path.as_path(), plan, EntryKind::Writable)?;
    }

    if let Some(readable) = rules.readable() {
        for path in readable {
            created = add_path_rule(created, path.as_path(), plan, EntryKind::Readable)?;
        }
    }

    if plan.has_scope(SandboxScope::UnixPaths) {
        for path in rules.connectable() {
            created = add_path_rule(created, path.as_path(), plan, EntryKind::Connectable)?;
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
