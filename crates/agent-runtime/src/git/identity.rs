//! Protected identities recorded before a newly created worktree can run agent code.

use crate::git::trusted::{BoundaryError, BoundaryIssue, WorktreeGitIdentity, WorktreeGitPaths};
use crate::store::Home;
use agent_core::config::AbsolutePath;
use std::io;
use std::path::{Component, Path, PathBuf};

#[cfg(test)]
mod tests;

/// Why a protected creation record could not be established or read.
#[derive(Debug, thiserror::Error)]
pub enum IdentityError {
    /// A contained file or directory cannot be accessed.
    #[error("cannot access protected hosted-bus identity")]
    File(#[from] io::Error),
    /// The protected record cannot be decoded.
    #[error("invalid protected hosted-bus identity")]
    Record(#[from] serde_json::Error),
    /// Independently recorded metadata was replaced.
    #[error(transparent)]
    Boundary(#[from] BoundaryError),
}

/// Paths saved before the first run can change the new checkout.
struct Record {
    /// Freshly created checkout.
    worktree: AbsolutePath,
    /// Admin directory selected by worktree creation.
    admin: AbsolutePath,
    /// Independently recorded repository metadata.
    common: AbsolutePath,
}

/// Derives a protected record key for a task or one of its verification checkouts.
///
/// # Errors
/// Returns invalid input for non-ordinary task keys or malformed verification layouts.
pub fn record_path(home: &Home, worktree: &Path) -> Result<PathBuf, IdentityError> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidInput, "invalid protected worktree key");
    let base = home.root().join("bus-host/identity");
    if worktree.starts_with(home.worktrees_dir()) {
        let relative = worktree.strip_prefix(home.worktrees_dir()).map_err(io::Error::other)?;
        if relative.components().count() != 2 || relative.components().any(|c| !matches!(c, Component::Normal(_))) {
            return Err(invalid().into());
        }
        return Ok(base.join(relative).with_extension("json"));
    }
    let relative = worktree
        .strip_prefix(home.root().join("verify"))
        .map_err(|source| io::Error::new(io::ErrorKind::InvalidInput, source))?;
    let parts: Vec<_> = relative.components().collect();
    match parts.as_slice() {
        [
            Component::Normal(task),
            Component::Normal(slot),
            Component::Normal(checkout),
        ] => {
            let slot = slot.to_str().ok_or_else(invalid)?;
            if task != checkout || !is_valid_task_verify_slot(slot) {
                return Err(invalid().into());
            }
            let checkout = checkout.to_str().ok_or_else(invalid)?;
            Ok(base
                .join("verify")
                .join(task)
                .join(slot)
                .join(format!("{checkout}.json")))
        }
        [
            Component::Normal(census),
            Component::Normal(attempt),
            Component::Normal(work),
            Component::Normal(checkout),
        ] if *census == "census" && *work == "work" => {
            let attempt = attempt.to_str().ok_or_else(invalid)?;
            if *checkout != attempt || !is_valid_census_attempt(attempt) {
                return Err(invalid().into());
            }
            Ok(base
                .join("verify")
                .join("census")
                .join(attempt)
                .join("work")
                .join(format!("{attempt}.json")))
        }
        _ => Err(invalid().into()),
    }
}

/// Whether `slot` names a canonical gate number (`1`, `2`, …) or disposable check directory (`check-<pid>-<number>`).
fn is_valid_task_verify_slot(slot: &str) -> bool {
    if let Ok(parsed) = slot.parse::<std::num::NonZeroU32>() {
        return parsed.to_string() == slot;
    }
    let Some(rest) = slot.strip_prefix("check-") else {
        return false;
    };
    let Some((pid, number)) = rest.split_once('-') else {
        return false;
    };
    let Ok(parsed_pid) = pid.parse::<u32>() else {
        return false;
    };
    let Ok(parsed_number) = number.parse::<u64>() else {
        return false;
    };
    parsed_pid.to_string() == pid && parsed_number.to_string() == number
}

/// Whether `attempt` names a canonical census attempt directory (`<commit>.attempt-<number>`).
fn is_valid_census_attempt(attempt: &str) -> bool {
    let Some((prefix, number)) = attempt.rsplit_once(".attempt-") else {
        return false;
    };
    if prefix.is_empty() {
        return false;
    }
    let Ok(parsed) = number.parse::<u64>() else {
        return false;
    };
    parsed.to_string() == number
}

/// Converts a filesystem path without discarding its validation error.
fn absolute(path: &Path) -> Result<AbsolutePath, IdentityError> {
    let text = path
        .to_str()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "non-UTF-8 identity"))?;
    text.parse()
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error).into())
}

/// Spells a path under the daemon's home with the home itself resolved. The home may be reached through a link the
/// operator chose; a link inside the checkout stays refused by the contained readers.
fn resolved(home: &Home, path: &Path) -> Result<PathBuf, IdentityError> {
    let relative = path.strip_prefix(home.root()).map_err(io::Error::other)?;
    Ok(home.root().canonicalize()?.join(relative))
}

/// Records a newly created worktree before any agent can change its pointer.
///
/// # Errors
/// Returns an error when paths, pointers, or the protected record cannot be read or written.
pub fn capture(home: &Home, worktree: &Path) -> Result<(), IdentityError> {
    let path = resolved(home, &record_path(home, worktree)?)?;
    let checkout = resolved(home, worktree)?;
    let read = crate::contained_file::read;
    let pointer = String::from_utf8(read(&checkout.join(".git"))?)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let target = pointer
        .trim_end()
        .strip_prefix("gitdir: ")
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid new worktree pointer"))?;
    let admin = checkout.join(target).canonicalize()?;
    let common = String::from_utf8(read(&admin.join("commondir"))?)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let record = Record {
        worktree: absolute(&checkout)?,
        admin: absolute(&admin)?,
        common: absolute(&admin.join(common.trim_end()).canonicalize()?)?,
    };
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("identity has no parent"))?;
    std::fs::create_dir_all(parent)?;
    std::fs::write(
        path,
        serde_json::to_vec(&serde_json::json!({
            "worktree": record.worktree, "admin": record.admin, "common": record.common,
        }))?,
    )?;
    Ok(())
}

/// Parses the JSON fields of a protected creation record.
fn parse_record(bytes: &[u8]) -> Result<Record, IdentityError> {
    let mut fields: std::collections::BTreeMap<String, AbsolutePath> = serde_json::from_slice(bytes)?;
    let mut field = |key| {
        fields
            .remove(key)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "incomplete protected identity"))
    };
    Ok(Record {
        worktree: field("worktree")?,
        admin: field("admin")?,
        common: field("common")?,
    })
}

/// Loads an independently recorded identity, never repairing one from mutable metadata.
///
/// # Errors
/// Returns an error for missing or invalid records, a mismatched checkout, or changed metadata.
pub fn load(home: &Home, worktree: &Path) -> Result<WorktreeGitIdentity, IdentityError> {
    let record_file = resolved(home, &record_path(home, worktree)?)?;
    let record = parse_record(&crate::contained_file::read(&record_file)?)?;
    let checkout = resolved(home, worktree)?;
    if record.worktree.as_path() != checkout {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "worktree record mismatch").into());
    }
    let identity = WorktreeGitIdentity::from_paths(WorktreeGitPaths {
        worktree: record.worktree,
        admin: record.admin,
        common: record.common,
    });
    identity.validate()?;
    Ok(identity)
}

/// Loads an independently recorded identity for daemon Git execution, never repairing a missing record.
///
/// # Errors
/// Returns [`BoundaryError::Refused`] with [`BoundaryIssue::MissingRecord`] when the protected record does not exist,
/// [`BoundaryIssue::WrongTarget`] when the record names another worktree, or another [`BoundaryError`] for invalid
/// paths, malformed records, or changed metadata.
pub fn load_for_git(home: &Home, worktree: &Path) -> Result<WorktreeGitIdentity, BoundaryError> {
    let identity = load_record_for_git(home, worktree)?;
    identity.validate()?;
    Ok(identity)
}

/// Loads and verifies the protected identity record for `worktree` without validating live Git metadata yet.
///
/// Deferred bound-Git commands call this alongside [`WorktreeGitIdentity::command_metadata`] inside a single blocking
/// task so metadata is not inspected twice.
pub(crate) fn load_record_for_git(home: &Home, worktree: &Path) -> Result<WorktreeGitIdentity, BoundaryError> {
    let key = record_path(home, worktree).map_err(|error| match error {
        IdentityError::File(source) if source.kind() == io::ErrorKind::InvalidInput => BoundaryError::Refused {
            path: worktree.to_owned(),
            issue: BoundaryIssue::InvalidPath,
        },
        IdentityError::File(source) => BoundaryError::Inspect {
            path: worktree.to_owned(),
            source,
        },
        IdentityError::Record(source) => BoundaryError::Inspect {
            path: worktree.to_owned(),
            source: io::Error::new(io::ErrorKind::InvalidData, source),
        },
        IdentityError::Boundary(boundary) => boundary,
    })?;
    let record_file = resolved(home, &key).map_err(|error| match error {
        IdentityError::File(source) => BoundaryError::Inspect { path: key, source },
        IdentityError::Record(source) => BoundaryError::Inspect {
            path: key,
            source: io::Error::new(io::ErrorKind::InvalidData, source),
        },
        IdentityError::Boundary(boundary) => boundary,
    })?;
    let bytes = crate::contained_file::read(&record_file).map_err(|source| {
        if source.kind() == io::ErrorKind::NotFound {
            BoundaryError::Refused {
                path: record_file.clone(),
                issue: BoundaryIssue::MissingRecord,
            }
        } else {
            BoundaryError::Inspect {
                path: record_file.clone(),
                source,
            }
        }
    })?;
    let record = parse_record(&bytes).map_err(|error| match error {
        IdentityError::Boundary(boundary) => boundary,
        IdentityError::File(_) | IdentityError::Record(_) => BoundaryError::Refused {
            path: record_file.clone(),
            issue: BoundaryIssue::InvalidPointer,
        },
    })?;
    let checkout = resolved(home, worktree).map_err(|error| match error {
        IdentityError::File(source) => BoundaryError::Inspect {
            path: worktree.to_owned(),
            source,
        },
        IdentityError::Record(source) => BoundaryError::Inspect {
            path: worktree.to_owned(),
            source: io::Error::new(io::ErrorKind::InvalidData, source),
        },
        IdentityError::Boundary(boundary) => boundary,
    })?;
    if record.worktree.as_path() != checkout {
        return Err(BoundaryError::Refused {
            path: record_file,
            issue: BoundaryIssue::WrongTarget,
        });
    }
    Ok(WorktreeGitIdentity::from_paths(WorktreeGitPaths {
        worktree: record.worktree,
        admin: record.admin,
        common: record.common,
    }))
}
