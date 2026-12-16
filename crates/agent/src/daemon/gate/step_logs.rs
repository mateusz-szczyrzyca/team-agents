//! Keeps the full logs of the steps of a gate that did not pass, next to the gate's own log.
//!
//! The verification checkout is removed when its gate ends, and with it `build/gate/`, where `tools/gate.sh` writes the
//! full output of each step. The gate log names only what the gate printed, so the full logs are copied into the task
//! directory before the checkout goes.
//!
//! The commit's own code runs in the checkout and can outlive the gate, so every step log is reached through the
//! descriptor of its directory, with no link followed in any component, and is checked on the open handle.

use std::ffi::CStr;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::path::{Path, PathBuf};

use agent_core::ids::TaskId;
use agent_core::log::LogEvent;
use agent_runtime::process::error_chain;
use rustix::fs::{FileType, Mode, OFlags, RawDir, RawDirEntry, open, openat};
use rustix::io::Errno;

/// Directories of a verification checkout, from the checkout down to the one `tools/gate.sh` writes the full log of each
/// step to. Each is opened from the descriptor of its parent, so a link in any of them is not followed.
const STEP_LOG_DIRS: [&str; 2] = ["build", "gate"];

/// The step name the gate gives its census listing (`gate-N.list.log`): no kept step log may take that name.
const CENSUS_LISTING_STEP: &str = "list";

/// Bytes of directory entries read per call while the step logs are listed.
const LISTING_BUFFER_BYTES: usize = 8192;

/// The most of a step's log that is kept. The end of a long log holds the failure, so the start is what is cut.
const KEPT_BYTES: u64 = 20 * 1024 * 1024;

/// What a kept step log says when the sandbox refused a file access: the message of `EACCES` and the name Rust's
/// `io::ErrorKind` gives it in a `Debug` print.
const REFUSAL_MARKERS: [&[u8]; 2] = [b"Permission denied", b"PermissionDenied"];

/// Why one step log could not be kept. Each variant names the file the failure happened to.
#[derive(Debug, thiserror::Error)]
enum KeepError {
    /// The step-log directory of the checkout cannot be opened.
    #[error("cannot open the step-log directory {path:?}")]
    Directory {
        /// Directory that was opened.
        path: PathBuf,
        /// The operating system's reason.
        #[source]
        source: io::Error,
    },
    /// The entries of the step-log directory cannot be listed.
    #[error("cannot list the step logs in {path:?}")]
    List {
        /// Directory that was listed.
        path: PathBuf,
        /// The operating system's reason.
        #[source]
        source: io::Error,
    },
    /// A step log cannot be opened as a regular file.
    #[error("cannot open the step log {path:?}")]
    Open {
        /// Step log that was opened.
        path: PathBuf,
        /// The operating system's reason.
        #[source]
        source: io::Error,
    },
    /// The gate log has no name from which the copies can be named.
    #[error("the gate log {path:?} has no file name to name its step logs by")]
    Name {
        /// The gate log.
        path: PathBuf,
    },
    /// The step log cannot be copied to the task directory.
    #[error("cannot copy the step log {path:?}")]
    Copy {
        /// Step log that was copied.
        path: PathBuf,
        /// The operating system's reason.
        #[source]
        source: io::Error,
    },
    /// The copy cannot be read back to look for refused file access.
    #[error("cannot read the kept step log {path:?}")]
    Scan {
        /// The kept copy.
        path: PathBuf,
        /// The operating system's reason.
        #[source]
        source: io::Error,
    },
    /// The copy is not named at the end of the gate log.
    #[error("cannot name the kept step log in the gate log {path:?}")]
    AppendLine {
        /// The gate log that should name the copy.
        path: PathBuf,
        /// The operating system's reason.
        #[source]
        source: io::Error,
    },
    /// The task that keeps the step logs ended without a result, a panic or a cancellation.
    #[error("the keeping of the step logs for {path:?} did not finish")]
    Worker {
        /// The gate log the step logs were kept for.
        path: PathBuf,
        /// How the task ended.
        #[source]
        source: tokio::task::JoinError,
    },
}

impl KeepError {
    /// The file the failure is about, for the log record.
    fn path(&self) -> &Path {
        match self {
            Self::Directory { path, .. }
            | Self::List { path, .. }
            | Self::Open { path, .. }
            | Self::Name { path }
            | Self::Copy { path, .. }
            | Self::Scan { path, .. }
            | Self::AppendLine { path, .. }
            | Self::Worker { path, .. } => path,
        }
    }
}

/// Copies the step logs of the checkout at `checkout` into the directory of `task`, as `<stem>.<step>.log` next to
/// `log` (the gate's own log, `<stem>.log`), and names each copy at the end of `log`.
///
/// Returns the steps whose kept log shows refused file access ([`REFUSAL_MARKERS`]), in the order they were kept.
///
/// A failure is logged and the rest is still kept: the gate's outcome does not depend on the copies, and the cause of
/// a failed gate is already in its own log. A checkout with no `build/gate/` has no step logs to keep.
pub(super) async fn keep(checkout: &Path, log: &Path, task: &TaskId) -> Vec<String> {
    let worker_checkout = checkout.to_path_buf();
    let worker_log = log.to_path_buf();
    let worker_task = task.clone();
    // The files are read with blocking calls: they run on a blocking thread, not on the runtime. The failures are
    // reported here, not on that thread: a blocking thread does not carry this task's log subscriber or span.
    let kept = tokio::task::spawn_blocking(move || keep_all(&worker_checkout, &worker_log, &worker_task)).await;
    match kept {
        Ok(Kept { refused, errors }) => {
            for error in &errors {
                report(task, error);
            }
            refused
        }
        Err(source) => {
            report(
                task,
                &KeepError::Worker {
                    path: log.to_path_buf(),
                    source,
                },
            );
            Vec::new()
        }
    }
}

/// What keeping the step logs of a checkout came to.
#[derive(Debug, Default)]
struct Kept {
    /// The steps whose kept log shows refused file access, in the order they were kept.
    refused: Vec<String>,
    /// The failures, in the order they happened.
    errors: Vec<KeepError>,
}

/// Keeps every step log of the checkout and returns the steps whose log shows refused file access and the failures. A
/// failure of one is returned and the others are still kept.
fn keep_all(checkout: &Path, log: &Path, task: &TaskId) -> Kept {
    let directory_path = STEP_LOG_DIRS
        .iter()
        .fold(checkout.to_path_buf(), |path, part| path.join(part));
    let directory = match open_step_directory(checkout) {
        Ok(Some(directory)) => directory,
        // A script that wrote no step log has none to keep.
        Ok(None) => return Kept::default(),
        Err(source) => {
            return Kept {
                refused: Vec::new(),
                errors: vec![KeepError::Directory {
                    path: directory_path,
                    source,
                }],
            };
        }
    };
    let mut kept = Kept::default();
    let mut buffer = [MaybeUninit::<u8>::uninit(); LISTING_BUFFER_BYTES];
    let mut entries = RawDir::new(&directory, &mut buffer[..]);
    while let Some(entry) = entries.next() {
        match entry {
            Ok(entry) => match keep_one(&directory, &directory_path, &entry, log, task) {
                Ok(Some(step)) => kept.refused.push(step),
                Ok(None) => {}
                Err(error) => kept.errors.push(error),
            },
            Err(source) => {
                // The listing cannot go on past a failed read: the entries not yet listed are not kept.
                kept.errors.push(KeepError::List {
                    path: directory_path,
                    source: source.into(),
                });
                return kept;
            }
        }
    }
    kept
}

/// Opens `build/gate` of the checkout, each component from the descriptor of the one before, with no link followed.
/// `None` when the checkout has no such directory.
fn open_step_directory(checkout: &Path) -> io::Result<Option<OwnedFd>> {
    let mut current = match open(
        checkout,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(fd) => fd,
        Err(errno) if errno == Errno::NOENT => return Ok(None),
        Err(errno) => return Err(errno.into()),
    };
    for part in STEP_LOG_DIRS {
        current = match openat(
            &current,
            part,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(fd) => fd,
            Err(errno) if errno == Errno::NOENT => return Ok(None),
            Err(errno) => return Err(errno.into()),
        };
    }
    Ok(Some(current))
}

/// Logs a step log that was not kept, with the file it is about and the reason.
fn report(task: &TaskId, error: &KeepError) {
    tracing::warn!(
        event = LogEvent::GateLogCopyFailed.as_str(),
        task = %task,
        path = %error.path().display(),
        error = %error_chain(error),
        "a full log of a failed gate step is not kept"
    );
}

/// Copies one entry of the step-log directory when it is a `<step>.log` regular file. Returns the step when its kept
/// log shows refused file access.
fn keep_one(
    directory: &OwnedFd,
    directory_path: &Path,
    entry: &RawDirEntry<'_>,
    log: &Path,
    task: &TaskId,
) -> Result<Option<String>, KeepError> {
    // A directory or a link is not a step log. An entry whose type the file system does not give is decided by the
    // open handle below.
    if !matches!(entry.file_type(), FileType::RegularFile | FileType::Unknown) {
        return Ok(None);
    }
    let file_name = entry.file_name();
    // A name that is not UTF-8 is not of the form `<step>.log`, so it is not a step log.
    let Ok(name) = file_name.to_str() else {
        return Ok(None);
    };
    // Only `<step>.log` files are step logs; anything else in the directory is not part of the gate's output.
    let Some(step) = name.strip_suffix(".log").filter(|step| !step.is_empty()) else {
        return Ok(None);
    };
    let log_stem = log
        .file_stem()
        .and_then(|stem| stem.to_str())
        .ok_or_else(|| KeepError::Name {
            path: log.to_path_buf(),
        })?;
    let kept_name = format!("{log_stem}.{}.log", kept_step_name(step));
    let step_path = directory_path.join(name);
    let (mut input, length) = open_step_log(directory.as_fd(), file_name).map_err(|source| KeepError::Open {
        path: step_path.clone(),
        source,
    })?;
    let kept_path = log.with_file_name(&kept_name);
    copy_open_capped(&mut input, length, &kept_path).map_err(|source| KeepError::Copy {
        path: step_path,
        source,
    })?;
    let line = format!("full log: tasks/{}/{kept_name}\n", task.as_str());
    append(log, &line).map_err(|source| KeepError::AppendLine {
        path: log.to_path_buf(),
        source,
    })?;
    // The copy is read back, not the checkout's file: the copy is the daemon's own and holds what the agent will read.
    let refused = shows_refusals(&kept_path).map_err(|source| KeepError::Scan {
        path: kept_path,
        source,
    })?;
    Ok(refused.then(|| step.to_owned()))
}

/// Whether the file at `path` holds one of the [`REFUSAL_MARKERS`].
fn shows_refusals(path: &Path) -> io::Result<bool> {
    // The copy is at most [`KEPT_BYTES`] and is read on a blocking thread: reading it whole keeps the search simple.
    let bytes = std::fs::read(path)?;
    Ok(REFUSAL_MARKERS
        .iter()
        .any(|marker| bytes.windows(marker.len()).any(|window| window == *marker)))
}

/// The part of a kept step-log name that stands for `step`, so that the names of the copies are distinct and none is
/// a file the daemon writes itself. A step named `list` becomes `_list`; a name that starts with `_` gets one more `_`.
/// Only `list` yields `_list`, so the two rules cannot meet.
fn kept_step_name(step: &str) -> String {
    if step == CENSUS_LISTING_STEP || step.starts_with('_') {
        return format!("_{step}");
    }
    step.to_owned()
}

/// Opens the step log `name` in `directory` for copying, and returns it with its length at open. The open does not
/// follow a link and does not wait for a FIFO, and only a regular file is accepted: the check is made on the open handle.
fn open_step_log(directory: BorrowedFd<'_>, name: &CStr) -> io::Result<(File, u64)> {
    let fd = openat(
        directory,
        name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    let input = File::from(fd);
    let metadata = input.metadata()?;
    if !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a step log must be a regular file",
        ));
    }
    Ok((input, metadata.len()))
}

/// Copies the step log `input`, whose length at open was `length`, to a new file `destination`. A log over [`KEPT_BYTES`]
/// keeps its last part, after one line that says how many bytes were cut. The copy stops at that length, so bytes that a
/// process appends to the file after the open are not copied and cannot make the copy endless.
fn copy_open_capped(input: &mut File, length: u64, destination: &Path) -> io::Result<()> {
    let cut = length.saturating_sub(KEPT_BYTES);
    let mut output = OpenOptions::new().write(true).create_new(true).open(destination)?;
    if cut > 0 {
        output.write_all(format!("[first {cut} bytes cut]\n").as_bytes())?;
        input.seek(SeekFrom::Start(cut))?;
    }
    io::copy(&mut Read::take(&mut *input, length.saturating_sub(cut)), &mut output)?;
    output.flush()
}

/// Appends `line` to the file at `path`.
fn append(path: &Path, line: &str) -> io::Result<()> {
    let mut file = OpenOptions::new().append(true).open(path)?;
    file.write_all(line.as_bytes())?;
    file.flush()
}

#[cfg(test)]
mod tests;
