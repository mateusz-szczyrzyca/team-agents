//! One-time upgrade of daemon-authored records from writable task directories.

use std::ffi::OsStr;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use agent_core::ids::TaskId;

use super::{Home, RECORDS_DIR, StoreError, create_dir, write_temp};

/// Marker of the first category: the gate, checks, context, worker ledgers and review reports. Its presence means that
/// category has been moved, so a later restart never imports a file that a run has written since.
const MIGRATED: &str = ".daemon-records-migrated";

/// Marker of the second category: the session prompt and the fix-pass findings, which the run reads through a copy.
const MIGRATED_PROMPTS: &str = ".daemon-records-migrated-2";

/// Marker of the run inputs: the startup intake has taken the description of every task that had one in its task
/// directory, so a later start takes nothing from a task directory a run could have written since.
const RUN_INPUTS_TAKEN: &str = ".daemon-run-inputs-taken";

/// Selects the file names of one category of records.
type NameFilter = fn(&str) -> bool;

/// Moves each category of daemon records once, and returns the files moved per task.
pub(super) fn migrate(home: &Home) -> Result<Vec<(TaskId, Vec<String>)>, StoreError> {
    let root = home.root().join(RECORDS_DIR);
    create_dir(&root)?;
    let categories = [
        (MIGRATED, is_record as NameFilter),
        (MIGRATED_PROMPTS, is_prompt_record),
    ];
    let mut moved: Vec<(TaskId, Vec<String>)> = Vec::new();
    for (marker, is_input) in categories {
        if marked(&root, marker)? {
            continue;
        }
        for (task, files) in move_category(home, is_input)? {
            match moved.iter_mut().find(|(known, _)| *known == task) {
                Some((_, known)) => known.extend(files),
                None => moved.push((task, files)),
            }
        }
        let published = write_temp(&root, b"1\n")?;
        published
            .persist(root.join(marker))
            .map_err(|error| StoreError::Replace {
                path: root.join(marker),
                source: error.error,
            })?;
        sync_dir(&root)?;
    }
    for (_, files) in &mut moved {
        files.sort();
    }
    Ok(moved)
}

/// Whether the startup intake of the run inputs still has to run: its marker is not there yet.
pub(super) fn run_inputs_pending(home: &Home) -> Result<bool, StoreError> {
    Ok(!marked(&home.root().join(RECORDS_DIR), RUN_INPUTS_TAKEN)?)
}

/// Writes the marker of the startup intake of the run inputs, durably, after the intake has run.
pub(super) fn mark_run_inputs_taken(home: &Home) -> Result<(), StoreError> {
    let root = home.root().join(RECORDS_DIR);
    let published = write_temp(&root, b"1\n")?;
    published
        .persist(root.join(RUN_INPUTS_TAKEN))
        .map_err(|error| StoreError::Replace {
            path: root.join(RUN_INPUTS_TAKEN),
            source: error.error,
        })?;
    sync_dir(&root)
}

/// Lists the tasks that have a task directory, in no particular order; a file in the tasks directory is not a task.
pub(super) fn task_directories(home: &Home) -> Result<Vec<TaskId>, StoreError> {
    let list_error = |source| StoreError::ListDir {
        path: home.tasks_dir(),
        source,
    };
    let mut tasks = Vec::new();
    for entry in std::fs::read_dir(home.tasks_dir()).map_err(list_error)? {
        let entry = entry.map_err(list_error)?;
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let Ok(task) = name.parse::<TaskId>() else { continue };
        if entry.file_type().map_err(list_error)?.is_dir() {
            tasks.push(task);
        }
    }
    Ok(tasks)
}

/// Whether the once-only marker `marker` exists in `root`; a missing marker is the answer `false`, any other failure is an error.
fn marked(root: &Path, marker: &str) -> Result<bool, StoreError> {
    match std::fs::symlink_metadata(root.join(marker)) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(StoreError::ListDir {
            path: root.join(marker),
            source,
        }),
    }
}

/// Moves every file of `home`'s task directories that `is_input` accepts into its task's records directory, and returns
/// the names moved per task. A file already in the records directory wins and the task directory's copy is set aside.
fn move_category(home: &Home, is_input: NameFilter) -> Result<Vec<(TaskId, Vec<String>)>, StoreError> {
    let mut moved = Vec::new();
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
            if !file.file_name().to_str().is_some_and(is_input) {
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
    Ok(moved)
}

/// The largest run input the intake copies: the bound of a PR description, so a copy never holds more than the daemon reads.
pub(super) const RUN_INPUT_BYTES: usize = 1 << 20;

/// Names of the run inputs in `dir`; a missing directory has none. A name that is not UTF-8 is not an input the daemon
/// names, so it is not listed.
pub(super) fn run_input_names(dir: &Path) -> Result<Vec<String>, StoreError> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(source) => {
            return Err(StoreError::ListDir {
                path: dir.to_owned(),
                source,
            });
        }
    };
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|source| StoreError::ListDir {
            path: dir.to_owned(),
            source,
        })?;
        if let Some(name) = entry.file_name().to_str().filter(|name| is_run_input(name)) {
            names.push(name.to_owned());
        }
    }
    Ok(names)
}

/// Removes a copy of a run's input; a copy that is already gone is the wanted state.
pub(super) fn remove_copy(path: PathBuf) -> Result<(), StoreError> {
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(StoreError::RemoveCopy { path, source }),
    }
}

/// Identifies a file that a run writes and the daemon takes over at the run's end: the PR description of the run or of
/// its item. The review findings are not one: the checkpoint reads them live, and no decision reads them.
fn is_run_input(name: &str) -> bool {
    let path = Path::new(name);
    let Some(stem) = path.file_stem().and_then(OsStr::to_str) else {
        return false;
    };
    let markdown = path.extension() == Some(OsStr::new("md"));
    name == "description.md" || (markdown && stem.starts_with("description-"))
}

/// Identifies the second category: the session prompt and the fix-pass findings, which a run reads through a copy.
fn is_prompt_record(name: &str) -> bool {
    name == "session-prompt.md" || (name.starts_with("fix-pass-") && name.ends_with("-findings.md"))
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
