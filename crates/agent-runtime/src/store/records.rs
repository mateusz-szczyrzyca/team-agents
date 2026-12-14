//! One-time upgrade of daemon-authored records from writable task directories.

use std::ffi::OsStr;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use agent_core::ids::TaskId;

use super::{Home, RECORDS_DIR, StoreError, create_dir, write_temp};

/// Installation-wide marker: later restarts must never import files produced by a run.
const MIGRATED: &str = ".daemon-records-migrated";

/// Moves only daemon-authored records; run-authored inputs remain in the task directory.
pub(super) fn migrate(home: &Home) -> Result<Vec<(TaskId, Vec<String>)>, StoreError> {
    let mut moved = Vec::new();
    let root = home.root().join(RECORDS_DIR);
    create_dir(&root)?;
    match std::fs::symlink_metadata(root.join(MIGRATED)) {
        Ok(_) => return Ok(moved),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(source) => return Err(StoreError::ListDir { path: root, source }),
    }
    let source = home.tasks_dir();
    let list_error = |source| StoreError::ListDir {
        path: home.tasks_dir(),
        source,
    };
    for entry in std::fs::read_dir(&source).map_err(list_error)? {
        let entry = entry.map_err(list_error)?;
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let Ok(task) = name.parse::<TaskId>() else { continue };
        let kind = entry.file_type().map_err(list_error)?;
        if !kind.is_dir() {
            return Err(StoreError::RecordType { path: entry.path() });
        }
        let destination = home.records_dir(&task);
        let mut files = Vec::new();
        let list_error = |source| StoreError::ListDir {
            path: entry.path(),
            source,
        };
        for file in std::fs::read_dir(entry.path()).map_err(list_error)? {
            let file = file.map_err(list_error)?;
            if !file.file_name().to_str().is_some_and(is_record) {
                continue;
            }
            let metadata = file.metadata().map_err(list_error)?;
            // A second name for the inode would stay writable by the run after the rename: refuse it like a symlink.
            if !metadata.file_type().is_file() || metadata.nlink() != 1 {
                return Err(StoreError::RecordType { path: file.path() });
            }
            if files.is_empty() {
                create_dir(&destination)?;
            }
            files.push(file.file_name().into_string().map_err(|name| StoreError::RecordType {
                path: entry.path().join(name),
            })?);
            let target = destination.join(file.file_name());
            match rustix::fs::renameat_with(
                rustix::fs::CWD,
                file.path(),
                rustix::fs::CWD,
                &target,
                rustix::fs::RenameFlags::NOREPLACE,
            ) {
                Ok(()) => {}
                Err(error) if error == rustix::io::Errno::EXIST => {
                    let mut old = file.file_name();
                    old.push(".old");
                    move_record(&file.path(), &entry.path().join(old))?;
                }
                Err(source) => {
                    return Err(StoreError::MoveRecord {
                        from: file.path(),
                        to: target,
                        source: source.into(),
                    });
                }
            }
        }
        if !files.is_empty() {
            sync_dir(&destination)?;
            sync_dir(&entry.path())?;
            files.sort();
            moved.push((task, files));
        }
    }
    let marker = write_temp(&root, b"1\n")?;
    marker
        .persist(root.join(MIGRATED))
        .map_err(|error| StoreError::Replace {
            path: root.join(MIGRATED),
            source: error.error,
        })?;
    sync_dir(&root)?;
    Ok(moved)
}

/// Identifies the baseline daemon-authored files without importing run-authored inputs.
fn is_record(name: &str) -> bool {
    matches!(
        name,
        "gate.json"
            | "gate-previous.json"
            | "checks.json"
            | "context.json"
            | "findings-shown.json"
            | "worker-step-claims.json"
            | "worker-steps.json"
            | "worker-step-refusals.json"
            | "worker-step-returns.json"
            | "worker-step-notices.json"
    ) || (name.starts_with("worker-recovery-") && Path::new(name).extension() == Some(OsStr::new("json")))
        || (name.starts_with("review-pr")
            && Path::new(name).extension() == Some(OsStr::new("md"))
            && !name.ends_with("-findings.md"))
}

/// Renames one record, preserving the original cause and both paths on failure.
fn move_record(from: &Path, to: &Path) -> Result<(), StoreError> {
    std::fs::rename(from, to).map_err(|source| StoreError::MoveRecord {
        from: from.to_owned(),
        to: to.to_owned(),
        source,
    })
}

/// Syncs both sides before publishing the installation-wide migration marker.
fn sync_dir(path: &Path) -> Result<(), StoreError> {
    std::fs::File::open(path)
        .and_then(|file| file.sync_all())
        .map_err(|source| StoreError::SyncDir {
            path: path.to_owned(),
            source,
        })
}
