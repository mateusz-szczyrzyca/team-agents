//! Keeps the full logs of the steps of a gate that did not pass, next to the gate's own log.
//!
//! The verification checkout is removed when its gate ends, and with it `build/gate/`, where `tools/gate.sh` writes the
//! full output of each step. The gate log names only what the gate printed, so the full logs are copied into the task
//! directory before the checkout goes.

use std::io::{self, SeekFrom};
use std::path::{Path, PathBuf};

use agent_core::ids::TaskId;
use agent_core::log::LogEvent;
use agent_runtime::process::error_chain;
use tokio::fs::DirEntry;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

/// Directory of a verification checkout where `tools/gate.sh` writes the full log of each step.
const STEP_LOG_DIR: &str = "build/gate";

/// The step whose kept copy would take the name of the gate's census listing (`gate-N.list.log`), so it is named apart.
const CENSUS_LISTING_STEP: &str = "list";

/// The most of a step's log that is kept. The end of a long log holds the failure, so the start is what is cut.
const KEPT_BYTES: u64 = 20 * 1024 * 1024;

/// Why one step log could not be kept. Each variant names the file the failure happened to.
#[derive(Debug, thiserror::Error)]
enum KeepError {
    /// The directory of the step logs cannot be listed.
    #[error("cannot list the step logs in {path:?}")]
    List {
        /// Directory that was listed.
        path: PathBuf,
        /// The operating system's reason.
        #[source]
        source: io::Error,
    },
    /// An entry of the directory cannot be inspected.
    #[error("cannot inspect the step log {path:?}")]
    Inspect {
        /// Entry that was inspected.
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
    /// The copy is not named at the end of the gate log.
    #[error("cannot name the kept step log in the gate log {path:?}")]
    AppendLine {
        /// The gate log that should name the copy.
        path: PathBuf,
        /// The operating system's reason.
        #[source]
        source: io::Error,
    },
}

impl KeepError {
    /// The file the failure is about, for the log record.
    fn path(&self) -> &Path {
        match self {
            Self::List { path, .. }
            | Self::Inspect { path, .. }
            | Self::Name { path }
            | Self::Copy { path, .. }
            | Self::AppendLine { path, .. } => path,
        }
    }
}

/// Copies the step logs of the checkout at `checkout` into the directory of `task`, as `<stem>.<step>.log` next to
/// `log` (the gate's own log, `<stem>.log`), and names each copy at the end of `log`.
///
/// A failure is logged and the rest is still kept: the gate's outcome does not depend on the copies, and the cause of
/// a failed gate is already in its own log. A checkout with no `build/gate/` has no step logs to keep.
pub(super) async fn keep(checkout: &Path, log: &Path, task: &TaskId) {
    let directory = checkout.join(STEP_LOG_DIR);
    let mut entries = match tokio::fs::read_dir(&directory).await {
        Ok(entries) => entries,
        // A script that wrote no step log has none to keep.
        Err(source) if source.kind() == io::ErrorKind::NotFound => return,
        Err(source) => {
            report(
                task,
                &KeepError::List {
                    path: directory,
                    source,
                },
            );
            return;
        }
    };
    loop {
        match entries.next_entry().await {
            Ok(Some(entry)) => {
                if let Err(error) = keep_one(&entry, log, task).await {
                    report(task, &error);
                }
            }
            Ok(None) => return,
            Err(source) => {
                report(
                    task,
                    &KeepError::List {
                        path: directory,
                        source,
                    },
                );
                return;
            }
        }
    }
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

/// Copies one entry of the step-log directory when it is a regular file named `<step>.log`.
async fn keep_one(entry: &DirEntry, log: &Path, task: &TaskId) -> Result<(), KeepError> {
    let step_path = entry.path();
    // `file_type` does not follow a symbolic link: a link is not a regular file and is not copied.
    let file_type = entry.file_type().await.map_err(|source| KeepError::Inspect {
        path: step_path.clone(),
        source,
    })?;
    if !file_type.is_file() {
        return Ok(());
    }
    let file_name = entry.file_name();
    // Only `<step>.log` files are step logs; anything else in the directory is not part of the gate's output.
    let Some(step) = file_name.to_str().and_then(|name| name.strip_suffix(".log")) else {
        return Ok(());
    };
    let log_stem = log
        .file_stem()
        .and_then(|stem| stem.to_str())
        .ok_or_else(|| KeepError::Name {
            path: log.to_path_buf(),
        })?;
    // The gate writes its census listing as `gate-N.list.log`: a copy of a step named `list` gets a name of its own.
    let kept_name = if step == CENSUS_LISTING_STEP {
        format!("{log_stem}.step-{step}.log")
    } else {
        format!("{log_stem}.{step}.log")
    };
    let destination = log.with_file_name(&kept_name);
    copy_capped(&step_path, &destination)
        .await
        .map_err(|source| KeepError::Copy {
            path: step_path,
            source,
        })?;
    let line = format!("full log: tasks/{}/{kept_name}\n", task.as_str());
    append(log, &line).await.map_err(|source| KeepError::AppendLine {
        path: log.to_path_buf(),
        source,
    })
}

/// Copies `source` to a new file `destination`. A file over [`KEPT_BYTES`] keeps its last part, after one line that
/// says how many bytes were cut.
async fn copy_capped(source: &Path, destination: &Path) -> io::Result<()> {
    let (mut input, length) = open_regular(source).await?;
    copy_open_capped(&mut input, length, destination).await
}

/// `O_NOFOLLOW` on Linux, the only platform the daemon runs on: the open fails on a symbolic link instead of following
/// it, so a step log swapped for a link after the directory check is not read from elsewhere.
const O_NOFOLLOW: i32 = 0o400_000;

/// `O_NONBLOCK` on Linux: the open of a FIFO returns at once instead of waiting for a writer, which would hold the gate
/// (the process group of the gate is killed only when the gate ends, and a child may keep a FIFO open).
const O_NONBLOCK: i32 = 0o4_000;

/// Opens a step log for copying and returns it with its length at open. Only a regular file is accepted: the open does
/// not follow a link and does not wait for a FIFO, and the check is made on the open handle, not on the path.
async fn open_regular(source: &Path) -> io::Result<(tokio::fs::File, u64)> {
    let input = tokio::fs::OpenOptions::new()
        .read(true)
        .custom_flags(O_NOFOLLOW | O_NONBLOCK)
        .open(source)
        .await?;
    let metadata = input.metadata().await?;
    if !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a step log must be a regular file",
        ));
    }
    Ok((input, metadata.len()))
}

/// Copies the step log `input`, whose length at open was `length`, to a new file `destination`. The copy stops at that
/// length, so bytes that a process appends to the file after the open are not copied and cannot make the copy endless.
async fn copy_open_capped(input: &mut tokio::fs::File, length: u64, destination: &Path) -> io::Result<()> {
    let cut = length.saturating_sub(KEPT_BYTES);
    let mut output = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(destination)
        .await?;
    if cut > 0 {
        output
            .write_all(format!("[first {cut} bytes cut]\n").as_bytes())
            .await?;
        input.seek(SeekFrom::Start(cut)).await?;
    }
    tokio::io::copy(&mut input.take(length.saturating_sub(cut)), &mut output).await?;
    output.flush().await
}

/// Appends `line` to the file at `path`.
async fn append(path: &Path, line: &str) -> io::Result<()> {
    let mut file = tokio::fs::OpenOptions::new().append(true).open(path).await?;
    file.write_all(line.as_bytes()).await?;
    file.flush().await
}

#[cfg(test)]
mod tests;
