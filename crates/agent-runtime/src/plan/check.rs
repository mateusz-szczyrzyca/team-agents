//! Execution of plan step checks.

use std::collections::BTreeMap;
use std::io::{self, SeekFrom};
use std::num::{NonZeroU32, NonZeroUsize};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::{Duration, Instant};

use agent_core::config::{AbsolutePath, EnvName, Program};
use agent_core::decide::worker_result::CheckOutcome;
use agent_core::ids::{ItemId, RunId, TaskId, TeamId};
use agent_core::plan::judge::{JudgementState, refuse_command};
use agent_core::plan::{Check, Step};
use agent_core::repo_path::RepoPath;
use agent_core::state::Timestamp;
use tokio::fs;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::time::timeout;

use crate::history::JudgementRecord;
use crate::process::{ExitReport, ProcessError, ProcessSpec, RunningProcess, Supervisor};
use crate::test_lock::{Expired, TEST_LOCK_MARK_VARIABLE, TimeoutTracker, read_wait_mark};

#[cfg(test)]
mod tests;

/// Errors that can happen while inspecting paths for checks.
#[derive(Debug, thiserror::Error)]
pub enum CheckError {
    /// A check duration overflowed the supported representation.
    #[error("check duration exceeds u64 milliseconds")]
    DurationOverflow {
        /// The integer conversion error.
        #[source]
        source: std::num::TryFromIntError,
    },
    /// The record of the running check cannot be written.
    #[error("cannot record the running check in {}", path.display())]
    RecordWrite {
        /// The record file.
        path: PathBuf,
        /// The OS failure.
        #[source]
        source: io::Error,
    },
    /// The record of a check left by a dead daemon cannot be read.
    #[error("cannot read the record of a running check in {}", path.display())]
    RecordRead {
        /// The record file.
        path: PathBuf,
        /// The OS failure.
        #[source]
        source: io::Error,
    },
    /// The record of a check left by a dead daemon does not hold a process ID.
    #[error("the record {} does not hold a process ID: {text:?}", path.display())]
    RecordInvalid {
        /// The record file.
        path: PathBuf,
        /// The text found in the file, trimmed.
        text: String,
        /// The parser's reason.
        #[source]
        source: std::num::ParseIntError,
    },
    /// The process ID of a check left by a dead daemon is not a process group that can be signalled.
    #[error("the process ID {pid} of a check left by a dead daemon is not a process group")]
    RecordNotGroup {
        /// The process ID found in the record.
        pid: u32,
    },
    /// The process ID of a check left by a dead daemon does not fit a signed process ID.
    #[error("the process ID {pid} of a check left by a dead daemon does not fit a process group")]
    RecordOutOfRange {
        /// The process ID found in the record.
        pid: u32,
        /// The integer conversion error.
        #[source]
        source: std::num::TryFromIntError,
    },
    /// The process group of a check left by a dead daemon cannot be ended.
    #[error("cannot end the process group {group} of a check left by a dead daemon")]
    RecordEnd {
        /// The process group that was to be ended.
        group: u32,
        /// The signal failure.
        #[source]
        source: crate::process::GroupSignalError,
    },
    /// The record of a finished check cannot be removed.
    #[error("cannot remove the record of a running check in {}", path.display())]
    RecordRemove {
        /// The record file.
        path: PathBuf,
        /// The OS failure.
        #[source]
        source: io::Error,
    },
}

/// Errors that can happen while preparing a command check process spec.
#[derive(Debug, thiserror::Error)]
enum CommandPreparationError {
    /// The worktree path is not valid UTF-8.
    #[error("worktree path is not valid UTF-8: {}", path.display())]
    NonUtf8WorktreePath {
        /// The non-UTF-8 path.
        path: PathBuf,
    },
    /// The running record path is not valid UTF-8.
    #[error("running check record path is not valid UTF-8: {}", path.display())]
    NonUtf8RecordPath {
        /// The non-UTF-8 path.
        path: PathBuf,
    },
    /// The worktree path cannot be parsed as an absolute path.
    #[error("invalid worktree path {}", path.display())]
    InvalidWorktreePath {
        /// The invalid path.
        path: PathBuf,
        /// The underlying value error.
        #[source]
        source: agent_core::config::InvalidValue,
    },
    /// The verification checkout refused to confine the command.
    #[error("cannot confine the check to its verification checkout")]
    Verification {
        /// Why the checkout refused the command.
        #[source]
        source: crate::verification::VerificationError,
    },
    /// An environment variable name is invalid.
    #[error("invalid environment variable name {name:?}")]
    InvalidEnvName {
        /// The invalid variable name.
        name: String,
        /// The underlying value error.
        #[source]
        source: agent_core::config::InvalidValue,
    },
    /// The spawning daemon's kernel start time in `/proc/<pid>/stat` cannot be read.
    #[error("cannot read daemon process {pid} start time in {}: {source}", path.display())]
    DaemonStartTime {
        /// The daemon process ID.
        pid: u32,
        /// The `/proc/<pid>/stat` path.
        path: PathBuf,
        /// The underlying I/O or parse failure.
        #[source]
        source: io::Error,
    },
}

/// Context for running a step check.
#[derive(Debug, Clone)]
pub struct CheckContext<'a> {
    /// The task's worktree directory.
    pub worktree: &'a Path,
    /// The task's directory in the store (`tasks/<task>`).
    pub task_dir: &'a Path,
    /// The current run ID, if any.
    pub run: Option<&'a RunId>,
    /// Timeout in seconds for command checks.
    pub check_seconds: u64,
    /// Prefixes of refused commands (e.g. `agent gate`, `make gate`).
    pub check_refuse: &'a [String],
    /// Environment variables for command checks.
    pub envs: &'a [(String, String)],
    /// Inherited variables removed before the command environment is installed.
    pub remove: &'a [agent_core::config::EnvName],
}

/// The result of executing a step check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JudgementResult {
    /// The outcome state.
    pub state: JudgementState,
    /// The check as a line, if any.
    pub check_line: Option<String>,
    /// Why the check failed or was refused, if any.
    pub reason: Option<String>,
    /// How long check execution took in milliseconds.
    pub duration_ms: u64,
    /// The task-relative output path, if an output file was written.
    pub output_path: Option<String>,
    /// Trailing output lines for mismatch notification.
    pub tail: String,
    /// Whether the check was refused because it matched `check_refuse`.
    pub gate_refused: bool,
}

impl JudgementResult {
    /// Converts this result into a [`JudgementRecord`] ready to be written to history.
    #[must_use]
    pub fn into_record(
        self,
        task: TaskId,
        team: TeamId,
        run: Option<RunId>,
        at: Timestamp,
        step: ItemId,
    ) -> JudgementRecord {
        JudgementRecord {
            task,
            team,
            run,
            at,
            step,
            state: self.state,
            check: self.check_line,
            reason: self.reason,
            duration_ms: self.duration_ms,
            output_path: self.output_path,
        }
    }
}

fn duration_millis(elapsed: std::time::Duration) -> Result<u64, CheckError> {
    u64::try_from(elapsed.as_millis()).map_err(|source| CheckError::DurationOverflow { source })
}

async fn check_exists(
    worktree: &Path,
    repo_path: &RepoPath,
    check_line: String,
) -> Result<JudgementResult, CheckError> {
    let start = Instant::now();
    let full_path = worktree.join(repo_path.as_str());

    let (state, reason) = if let Err(error) = fs::symlink_metadata(&full_path).await {
        let reason = if error.kind() == io::ErrorKind::NotFound {
            format!("path does not exist: {}", repo_path.as_str())
        } else {
            format!("cannot inspect path {}: {error}", repo_path.as_str())
        };
        (JudgementState::Mismatch, Some(reason))
    } else {
        let canonical_worktree = fs::canonicalize(worktree).await;
        let canonical_path = fs::canonicalize(&full_path).await;
        match (canonical_worktree, canonical_path) {
            (Ok(base), Ok(target)) => {
                if target.starts_with(&base) {
                    (JudgementState::Confirmed, None)
                } else {
                    (
                        JudgementState::Mismatch,
                        Some(format!("path escapes worktree: {}", repo_path.as_str())),
                    )
                }
            }
            (Err(error), _) => (
                JudgementState::Mismatch,
                Some(format!("cannot resolve worktree {}: {error}", worktree.display())),
            ),
            (_, Err(error)) => (
                JudgementState::Mismatch,
                Some(format!("cannot resolve path {}: {error}", repo_path.as_str())),
            ),
        }
    };

    let duration_ms = duration_millis(start.elapsed())?;
    Ok(JudgementResult {
        state,
        check_line: Some(check_line),
        reason,
        duration_ms,
        output_path: None,
        tail: String::new(),
        gate_refused: false,
    })
}

/// The file, in the task's `checks` directory, that holds the process group of the command check running now.
const RUNNING_RECORD: &str = "running";

/// The record of the running command check of a task whose directory is `task_dir`.
fn running_record_path(task_dir: &Path) -> PathBuf {
    task_dir.join("checks").join(RUNNING_RECORD)
}

/// Where a command check runs: in the task's live worktree, or in the verification checkout of the commit it judges.
#[derive(Clone, Copy)]
enum Placement<'a> {
    /// The task's live worktree.
    Worktree,
    /// The checkout of the judged commit, confined by its sandbox.
    Verified(&'a crate::verification::VerificationCheckout, &'a AbsolutePath),
}

impl Placement<'_> {
    /// Confines `spec` to this placement: its directory and environment, and the sandbox wrapper of the checkout.
    /// The wrapper is the `agent` binary beside the running daemon, as for the runs.
    fn place(self, spec: ProcessSpec) -> Result<ProcessSpec, CommandPreparationError> {
        match self {
            Self::Worktree => Ok(spec),
            Self::Verified(checkout, agent_binary_dir) => checkout
                .process_spec(spec, agent_binary_dir)
                .map_err(|source| CommandPreparationError::Verification { source }),
        }
    }
}

/// Maximum number of bytes read from the end of a command's log file for tail extraction.
const TAIL_BYTES: u64 = 64 * 1024;
/// Maximum number of trailing lines returned in a mismatch tail.
const TAIL_LINES: usize = 40;

/// Reads the last 40 lines (within the last 64 KiB) of the output at `path`, the output of a check that a run is sent back for.
///
/// # Errors
/// [`io::Error`] when the file cannot be opened or read.
pub async fn read_check_tail(path: &Path) -> Result<String, io::Error> {
    read_tail(path).await
}

/// Reads the last [`TAIL_LINES`] lines (up to [`TAIL_BYTES`]) from `path`.
async fn read_tail(path: &Path) -> Result<String, io::Error> {
    let mut file = fs::File::open(path).await?;
    let metadata = file.metadata().await?;
    let length = metadata.len();
    let start = length.saturating_sub(TAIL_BYTES);
    file.seek(SeekFrom::Start(start)).await?;
    let mut bytes = Vec::new();
    file.take(TAIL_BYTES).read_to_end(&mut bytes).await?;
    let text = String::from_utf8_lossy(&bytes);
    let mut lines: Vec<&str> = text.lines().collect();
    if start > 0 && !lines.is_empty() {
        lines.remove(0);
    }
    let keep = lines.len().saturating_sub(TAIL_LINES);
    Ok(lines.into_iter().skip(keep).collect::<Vec<_>>().join("\n"))
}

/// Resolves the absolute log file path and task-relative output path for `step_id`.
async fn check_log_paths(checks_dir: &Path, run_id: Option<&RunId>, step_id: ItemId) -> io::Result<(PathBuf, String)> {
    let (target_dir, rel_path) = match run_id {
        Some(run) => (
            checks_dir.join(run.as_str()),
            format!("checks/{}/{step_id}.log", run.as_str()),
        ),
        None => (checks_dir.to_path_buf(), format!("checks/{step_id}.log")),
    };
    fs::create_dir_all(&target_dir).await?;
    let log_path = target_dir.join(format!("{step_id}.log"));
    Ok((log_path, rel_path))
}

/// Keeps the primary mismatch reason when process cleanup also fails.
fn with_cleanup_result(reason: String, cleanup: Result<(), crate::process::ProcessError>) -> String {
    match cleanup {
        Ok(()) => reason,
        Err(error) => format!("{reason}; process cleanup failed: {error}"),
    }
}

/// How long one uninterrupted wait of a step check in the machine's test-lock line may last. A longer wait means the
/// lock is held by other runs for too long: the check is stopped and not judged, never failed.
pub const CHECK_LOCK_WAIT_LIMIT: Duration = Duration::from_mins(60);

/// What the reason of a check stopped for a wait in the test lock's line starts with: such a check is not judged.
pub const LOCK_WAIT_NOT_JUDGED: &str = "not judged: waited ";

/// How often the wait mark of a step check is read while the check runs, so that a wait in line is seen within a second.
const LOCK_MARK_TICK: Duration = Duration::from_secs(1);

/// The wait mark of a command check: the file that its environment names as `TEST_LOCK_MARK`, or `None` for a command
/// that is not given one, which keeps the plain time bound. When the environment names it more than once, the last
/// value wins, as it does in the command's environment (`prepare_process_spec_with_script`), so the watcher and the
/// child read the same file.
fn lock_mark<'a>(context: &CheckContext<'a>) -> Option<&'a Path> {
    context
        .envs
        .iter()
        .rev()
        .find(|(name, _)| name.as_str() == TEST_LOCK_MARK_VARIABLE)
        .map(|(_, value)| Path::new(value.as_str()))
}

/// Waits for `process` to exit or reach `check_seconds`, returning the state and reason. A command with a `lock_mark`
/// is watched for its wait in the machine's test-lock line, which does not count towards `check_seconds`.
/// Cleanup failure prevents confirmation to ensure no unmanaged processes survive.
async fn wait_child_outcome(
    mut process: RunningProcess,
    check_seconds: u64,
    lock_mark: Option<&Path>,
    lock_wait_limit: Duration,
) -> (JudgementState, Option<String>) {
    let waited = match lock_mark {
        Some(mark) => wait_watching_lock(&mut process, check_seconds, mark, lock_wait_limit).await,
        None => timeout(Duration::from_secs(check_seconds), process.wait())
            .await
            .map_err(|_elapsed| Expired::Timeout),
    };
    match waited {
        Ok(Ok(exit)) => {
            if let Err(error) = process.stop(Duration::ZERO).await {
                return (
                    JudgementState::Mismatch,
                    Some(format!("process cleanup failed: {error}")),
                );
            }
            match exit {
                ExitReport::Exited { code: 0 } => (JudgementState::Confirmed, None),
                ExitReport::Exited { code } => (
                    JudgementState::Mismatch,
                    Some(format!("check failed with exit code {code}")),
                ),
                ExitReport::Signaled { signal } => (
                    JudgementState::Mismatch,
                    Some(format!("check terminated by signal {signal}")),
                ),
            }
        }
        Ok(Err(error)) => {
            let cleanup = process.stop(Duration::ZERO).await.map(|_report| ());
            (
                JudgementState::Mismatch,
                Some(with_cleanup_result(format!("check wait failed: {error}"), cleanup)),
            )
        }
        Err(Expired::Timeout) => {
            let cleanup = process.stop(Duration::from_secs(5)).await.map(|_report| ());
            (
                JudgementState::Mismatch,
                Some(with_cleanup_result(
                    format!("{RAN_PAST}{check_seconds} seconds"),
                    cleanup,
                )),
            )
        }
        Err(Expired::LockWait { waited }) => {
            let cleanup = process.stop(Duration::from_secs(5)).await.map(|_report| ());
            (
                JudgementState::Declared,
                Some(with_cleanup_result(
                    format!(
                        "{LOCK_WAIT_NOT_JUDGED}{} minutes in line for the test lock",
                        waited.as_secs() / 60
                    ),
                    cleanup,
                )),
            )
        }
    }
}

/// Waits for `process` to exit, reading the wait mark at `mark` every [`LOCK_MARK_TICK`]. Returns the exit result, or
/// why the wait ended first: the time that is not spent in line for the test lock reached `check_seconds`, or one wait
/// in line lasted longer than [`CHECK_LOCK_WAIT_LIMIT`]. The process is not stopped here.
async fn wait_watching_lock(
    process: &mut RunningProcess,
    check_seconds: u64,
    mark: &Path,
    lock_wait_limit: Duration,
) -> Result<Result<ExitReport, ProcessError>, Expired> {
    let mut tracker = TimeoutTracker::new(Instant::now(), Duration::from_secs(check_seconds), lock_wait_limit);
    loop {
        tokio::select! {
            exit = process.wait() => return Ok(exit),
            () = tokio::time::sleep(LOCK_MARK_TICK) => {
                let observed = read_wait_mark(mark).await;
                if let Some(expired) = tracker.advance(Instant::now(), std::time::SystemTime::now(), observed) {
                    return Err(expired);
                }
            }
        }
    }
}

/// Maximum number of raw stat characters retained in recovery diagnostics.
const STAT_DIAGNOSTIC_CHARACTERS: usize = 160;

/// Returns a short one-line rendering of `/proc/<pid>/stat` content for diagnostics.
fn elide_stat(stat: &str) -> String {
    let mut text = String::new();
    for (index, ch) in stat.chars().enumerate() {
        if index >= STAT_DIAGNOSTIC_CHARACTERS {
            text.push('…');
            break;
        }
        text.push(if ch == '\n' { ' ' } else { ch });
    }
    text
}

/// One field of a read `/proc/<pid>/stat` could not be parsed as the recovery read needs it.
#[derive(Debug, thiserror::Error)]
#[error("{}: {field} must be {expected}, got {value:?}: {stat}", path.display())]
struct StatFieldError {
    /// The stat file that was read.
    path: PathBuf,
    /// What the field must be.
    field: &'static str,
    /// The value the field must hold.
    expected: &'static str,
    /// The value found in the stat.
    value: String,
    /// The stat that was read, elided for diagnostics.
    stat: String,
    /// The parser's reason.
    #[source]
    source: std::num::ParseIntError,
}

/// Builds the `InvalidData` error of one field of a read stat: the message names the stat file, the field, what it
/// must be and the value found, with the elided stat for context, and the parse error stays reachable as the source.
fn stat_field_error(
    stat_path: &Path,
    value: &str,
    field: &'static str,
    expected: &'static str,
    stat: &str,
    source: std::num::ParseIntError,
) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        StatFieldError {
            path: stat_path.to_owned(),
            field,
            expected,
            value: value.to_owned(),
            stat: elide_stat(stat),
            source,
        },
    )
}

/// Reads the process group ID (field 5) and kernel start time (field 22, in clock ticks since boot) of `pid` from
/// `<proc_root>/<pid>/stat`. Returns `Ok(None)` when the process does not exist, and a group ID of `None` only when
/// the stat names its group exactly `-1`.
///
/// The kernel prints `-1` as field 5 of a task that is exiting and whose signal-handling structure is gone. Recovery
/// must treat exactly such an entry as carrying no group information (a `-1` can never match a recorded group ID)
/// instead of failing — `do_task_stat` of `fs/proc/array.c` (torvalds/linux v6.12) initializes `pid_t ppid = 0,
/// pgid = -1, sid = -1` and assigns `pgid = task_pgrp_nr_ns(task, ns)` only inside `if (lock_task_sighand(task,
/// &flags)) { … }`, printing the field at `seq_put_decimal_ll(m, " ", pgid)`. A field 5 that is neither `-1` nor a
/// non-negative integer is a corrupted read and fails the check, with the parse error kept as the source.
fn process_stat_group_and_ticks_in(proc_root: &Path, pid: u32) -> io::Result<Option<(Option<u32>, u64)>> {
    let stat_path = proc_root.join(pid.to_string()).join("stat");
    let stat = match std::fs::read_to_string(&stat_path) {
        Ok(stat) => stat,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) if error.raw_os_error() == Some(rustix::io::Errno::SRCH.raw_os_error()) => return Ok(None),
        Err(error) => return Err(error),
    };
    let Some((_, after_comm)) = stat.rsplit_once(')') else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "malformed {} (no task name): {}",
                stat_path.display(),
                elide_stat(&stat)
            ),
        ));
    };
    let mut fields = after_comm.split_whitespace();
    let Some(pgrp_field) = fields.nth(2) else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{} has no group ID field: {}", stat_path.display(), elide_stat(&stat)),
        ));
    };
    let pgrp = if pgrp_field == "-1" {
        None
    } else {
        Some(pgrp_field.parse::<u32>().map_err(|error| {
            stat_field_error(
                &stat_path,
                pgrp_field,
                "the group ID (field 5)",
                "-1 or a non-negative integer",
                &stat,
                error,
            )
        })?)
    };
    let Some(ticks_field) = fields.nth(16) else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{} has no start time field: {}", stat_path.display(), elide_stat(&stat)),
        ));
    };
    let ticks = ticks_field.parse::<u64>().map_err(|error| {
        stat_field_error(
            &stat_path,
            ticks_field,
            "the start time (field 22)",
            "a count of clock ticks",
            &stat,
            error,
        )
    })?;
    Ok(Some((pgrp, ticks)))
}

/// Reads the kernel start time (field 22 of `/proc/<pid>/stat`, in clock ticks since boot) of process `pid`.
/// Returns `Ok(None)` when the process does not exist.
fn process_start_ticks(pid: u32) -> io::Result<Option<u64>> {
    Ok(process_stat_group_and_ticks_in(Path::new("/proc"), pid)?.map(|(_group, ticks)| ticks))
}

/// Whether any live process in `proc_root` (`/proc`) belongs to process group `group` and started at or after
/// `recorded_ticks`.
fn process_group_has_member_since_in(proc_root: &Path, group: u32, recorded_ticks: u64) -> io::Result<bool> {
    let entries = match std::fs::read_dir(proc_root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            // A `/proc/<pid>` entry can disappear between `read_dir` and `readdir` as a process exits.
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) if error.raw_os_error() == Some(rustix::io::Errno::SRCH.raw_os_error()) => continue,
            Err(error) => return Err(error),
        };
        // Non-process entries in `/proc` (such as `self`, `cpuinfo`, or non-UTF-8 names) have no numeric PID.
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let Ok(pid) = name.parse::<u32>() else {
            continue;
        };
        // `process_stat_group_and_ticks_in` maps `NotFound` and `ESRCH` (a process that exited during the scan) to
        // `Ok(None)`, and a group ID of exactly `-1` (the kernel prints it for a task losing its signal-handling
        // structure while it exits — `do_task_stat` of `fs/proc/array.c` starts `pgid` at `-1` and assigns the pgrp
        // only under a held sighand lock) to a `None` group that can never match the recorded one. Any other group
        // that is not a non-negative integer fails the scan: recovery must not skip corrupted `/proc` entries. Any
        // other I/O failure is propagated so recovery never removes the record blindly.
        if let Some((pgrp, ticks)) = process_stat_group_and_ticks_in(proc_root, pid)?
            && pgrp.is_some_and(|pgrp| pgrp == group)
            && ticks >= recorded_ticks
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether any live process in `/proc` belongs to process group `group` and started at or after `recorded_ticks`.
fn process_group_has_member_since(group: u32, recorded_ticks: u64) -> io::Result<bool> {
    process_group_has_member_since_in(Path::new("/proc"), group, recorded_ticks)
}

/// Atomically renames `temp` over `record`, retaining any non-`NotFound` cleanup failure of `temp` alongside the
/// rename error if the rename fails.
async fn replace_running_record(temp: &Path, record: &Path) -> io::Result<()> {
    if let Err(rename_error) = fs::rename(temp, record).await {
        return Err(match fs::remove_file(temp).await {
            Ok(()) => rename_error,
            Err(remove_error) if remove_error.kind() == io::ErrorKind::NotFound => rename_error,
            Err(remove_error) => io::Error::new(
                rename_error.kind(),
                format!(
                    "{rename_error}; cannot remove temporary record {}: {remove_error}",
                    temp.display()
                ),
            ),
        });
    }
    Ok(())
}

/// Writes the process group ID and kernel start time of `process` to `record` via an atomic rename so `record` is never
/// truncated in place after the child shell has started.
async fn record_running_process(process: &RunningProcess, record: &Path) -> io::Result<()> {
    let pid = process.id().get();
    let ticks = process_start_ticks(pid)?.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("process {pid} exited before its start time could be read"),
        )
    })?;
    let temp = record.with_extension("daemon");
    fs::write(&temp, format!("{pid} {ticks}\n")).await?;
    replace_running_record(&temp, record).await
}

/// Removes `record` after a check or preparation failure, appending any non-`NotFound` removal error to `reason`.
async fn remove_running_record(record: &Path, reason: String) -> String {
    match fs::remove_file(record).await {
        Ok(()) => reason,
        Err(error) if error.kind() == io::ErrorKind::NotFound => reason,
        Err(error) => format!(
            "{reason}; cannot remove the record of the running check {}: {error}",
            record.display()
        ),
    }
}

/// Waits for `process`, which is recorded in `record` while it runs, and removes the record when it has ended.
/// A process that cannot be recorded is ended at once: nothing runs that a restarted daemon could not find.
async fn wait_recorded(
    process: RunningProcess,
    record: &Path,
    check_seconds: u64,
    lock_mark: Option<&Path>,
    lock_wait_limit: Duration,
) -> (JudgementState, Option<String>) {
    let (state, mut reason) = match record_running_process(&process, record).await {
        Ok(()) => wait_child_outcome(process, check_seconds, lock_mark, lock_wait_limit).await,
        Err(error) => {
            let cleanup = process.stop(Duration::ZERO).await.map(|_report| ());
            (
                JudgementState::Mismatch,
                Some(with_cleanup_result(
                    format!("cannot record the running check in {}: {error}", record.display()),
                    cleanup,
                )),
            )
        }
    };
    // A record that was never written (the Err arm above) is absent: that is the expected state, not a failure.
    if let Err(error) = fs::remove_file(record).await
        && error.kind() != io::ErrorKind::NotFound
    {
        let failure = format!(
            "cannot remove the record of the running check {}: {error}",
            record.display()
        );
        reason = Some(match reason.take() {
            Some(primary) => format!("{primary}; {failure}"),
            None => failure,
        });
    }
    (state, reason)
}

/// Extracts mismatch output, retaining an output-read failure alongside the primary reason.
async fn resolve_mismatch_tail(state: JudgementState, log_path: &Path, reason: &mut Option<String>) -> String {
    if state != JudgementState::Mismatch {
        return String::new();
    }
    match read_tail(log_path).await {
        Ok(tail) => tail,
        Err(error) => {
            let failure = format!("cannot read check output {}: {error}", log_path.display());
            *reason = Some(match reason.take() {
                Some(primary) => format!("{primary}; {failure}"),
                None => failure,
            });
            String::new()
        }
    }
}

/// Prepares the [`ProcessSpec`] for running `command_str` in a shell with output redirected, supervised against
/// the spawning daemon process (`daemon_pid`, `daemon_ticks`).
fn prepare_process_spec_for_daemon(
    context: &CheckContext<'_>,
    command_str: &str,
    record: &Path,
    log_path: PathBuf,
    daemon_pid: u32,
    daemon_ticks: u64,
) -> Result<ProcessSpec, CommandPreparationError> {
    let gate_script = concat!(
        "rec=\"$1\"; cmd=\"$2\"; dpid=\"$3\"; dticks=\"$4\"; ",
        "[ -f \"$rec\" ] && ",
        "read -r s < \"/proc/$$/stat\" && set -- ${s#*)} && cticks=\"${20}\" && ",
        "read -r ds < \"/proc/$dpid/stat\" && set -- ${ds#*)} && [ \"$1\" != \"Z\" ] && [ \"${20}\" = \"$dticks\" ] && ",
        "printf '%s %s\\n' \"$$\" \"$cticks\" > \"$rec.child\" && mv -f \"$rec.child\" \"$rec\" && ",
        "if read -r ds < \"/proc/$dpid/stat\" && set -- ${ds#*)} && [ \"$1\" != \"Z\" ] && [ \"${20}\" = \"$dticks\" ]; then ",
        "exec /bin/sh -c \"$cmd\"; ",
        "else rm -f \"$rec\"; exit 125; fi"
    )
    .to_owned();
    prepare_process_spec_with_script(
        context,
        command_str,
        record,
        log_path,
        daemon_pid,
        daemon_ticks,
        gate_script,
    )
}

/// Builds the process specification with the wrapper's chosen recovery handshake.
fn prepare_process_spec_with_script(
    context: &CheckContext<'_>,
    command_str: &str,
    record: &Path,
    log_path: PathBuf,
    daemon_pid: u32,
    daemon_ticks: u64,
    gate_script: String,
) -> Result<ProcessSpec, CommandPreparationError> {
    let program = Program::posix_shell();
    let worktree_str = context
        .worktree
        .to_str()
        .ok_or_else(|| CommandPreparationError::NonUtf8WorktreePath {
            path: context.worktree.to_path_buf(),
        })?;
    let record_str = record
        .to_str()
        .ok_or_else(|| CommandPreparationError::NonUtf8RecordPath {
            path: record.to_path_buf(),
        })?;
    let working_dir =
        AbsolutePath::from_str(worktree_str).map_err(|source| CommandPreparationError::InvalidWorktreePath {
            path: context.worktree.to_path_buf(),
            source,
        })?;
    let mut env_map = BTreeMap::new();
    for (key, val) in context.envs {
        let name = EnvName::from_str(key).map_err(|source| CommandPreparationError::InvalidEnvName {
            name: key.clone(),
            source,
        })?;
        env_map.insert(name, val.clone());
    }
    Ok(ProcessSpec {
        program,
        args: vec![
            "-c".to_owned(),
            gate_script,
            "sh".to_owned(),
            record_str.to_owned(),
            command_str.to_owned(),
            daemon_pid.to_string(),
            daemon_ticks.to_string(),
        ],
        env: env_map,
        remove: context.remove.to_vec(),
        working_dir,
        stdout_file: log_path.clone(),
        stderr_file: log_path,
    })
}

/// Reads the spawning daemon's kernel start time from `<proc_root>/<daemon_pid>/stat`, returning a typed
/// [`CommandPreparationError::DaemonStartTime`] when the file is missing, unreadable, or malformed.
fn read_daemon_start_ticks_in(proc_root: &Path, daemon_pid: u32) -> Result<u64, CommandPreparationError> {
    let stat_path = proc_root.join(daemon_pid.to_string()).join("stat");
    let stat = process_stat_group_and_ticks_in(proc_root, daemon_pid).map_err(|source| {
        CommandPreparationError::DaemonStartTime {
            pid: daemon_pid,
            path: stat_path.clone(),
            source,
        }
    })?;
    stat.map(|(_, ticks)| ticks)
        .ok_or_else(|| CommandPreparationError::DaemonStartTime {
            pid: daemon_pid,
            path: stat_path.clone(),
            source: io::Error::new(
                io::ErrorKind::NotFound,
                format!("process {daemon_pid} has no stat entry at {}", stat_path.display()),
            ),
        })
}

/// Prepares the [`ProcessSpec`] for running `command_str` in a shell with output redirected, reading the
/// spawning daemon's kernel start time from `<proc_root>/<daemon_pid>/stat`.
fn prepare_process_spec_in(
    proc_root: &Path,
    context: &CheckContext<'_>,
    command_str: &str,
    record: &Path,
    log_path: PathBuf,
    daemon_pid: u32,
) -> Result<ProcessSpec, CommandPreparationError> {
    let daemon_ticks = read_daemon_start_ticks_in(proc_root, daemon_pid)?;
    prepare_process_spec_for_daemon(context, command_str, record, log_path, daemon_pid, daemon_ticks)
}

/// Prepares the [`ProcessSpec`] for running `command_str` in a shell with output redirected.
/// The child shell verifies that the spawning daemon process is alive and matches its start time before and after
/// writing its process ID (`$$`) and kernel start time (field 22 of `/proc/$$/stat`) to `record.child` and atomically
/// renaming it over `record`, then `exec`s `/bin/sh -c` in the same process ID and process group.
fn prepare_process_spec(
    context: &CheckContext<'_>,
    command_str: &str,
    record: &Path,
    log_path: PathBuf,
) -> Result<ProcessSpec, CommandPreparationError> {
    prepare_process_spec_in(
        Path::new("/proc"),
        context,
        command_str,
        record,
        log_path,
        std::process::id(),
    )
}

/// Prepares a verified child that waits for the daemon's recoverable record before executing.
fn prepare_verified_process_spec(
    context: &CheckContext<'_>,
    command: &str,
    record: &Path,
    log: PathBuf,
) -> Result<ProcessSpec, CommandPreparationError> {
    let script = concat!(
        "rec=\"$1\"; cmd=\"$2\"; dpid=\"$3\"; dticks=\"$4\"; ",
        "read -r s < \"/proc/$$/stat\" || exit 125; set -- ${s#*)}; cticks=\"${20}\"; ",
        "daemon_alive() { read -r ds < \"/proc/$dpid/stat\" && set -- ${ds#*)} && ",
        "[ \"$1\" != \"Z\" ] && [ \"${20}\" = \"$dticks\" ]; }; ",
        "while :; do daemon_alive || exit 125; ",
        "if read -r pid ticks < \"$rec\" && [ \"$pid\" = \"$$\" ] && [ \"$ticks\" = \"$cticks\" ]; then break; fi; ",
        "sleep 0.01 || exit 125; done; ",
        "daemon_alive || exit 125; exec /bin/sh -c \"$cmd\""
    );
    // The child cannot write the task directory. Only the daemon releases it by atomically recording its identity;
    // recovery can therefore trust an empty record to mean that no verified command has executed yet.
    let daemon_pid = std::process::id();
    let daemon_ticks = read_daemon_start_ticks_in(Path::new("/proc"), daemon_pid)?;
    prepare_process_spec_with_script(
        context,
        command,
        record,
        log,
        daemon_pid,
        daemon_ticks,
        script.to_owned(),
    )
}

/// Executes a command check for `step` within `context`.
///
/// Prepared command execution engine for plan step command checks.
///
/// # Errors
/// [`CheckError::DurationOverflow`] if the measured check duration exceeds `u64` milliseconds.
pub async fn execute_command_check(
    context: &CheckContext<'_>,
    step: &Step,
    command_str: &str,
) -> Result<JudgementResult, CheckError> {
    execute_command_check_with_lock_limit(context, step, command_str, CHECK_LOCK_WAIT_LIMIT).await
}

/// Executes a command check for `step` within `context`, as [`execute_command_check`] does, except that one wait in the
/// test lock's line may last at most `lock_wait_limit` before the check is stopped and not judged.
///
/// # Errors
/// [`CheckError::DurationOverflow`] if the measured check duration exceeds `u64` milliseconds.
pub async fn execute_command_check_with_lock_limit(
    context: &CheckContext<'_>,
    step: &Step,
    command_str: &str,
    lock_wait_limit: Duration,
) -> Result<JudgementResult, CheckError> {
    run_command_check(context, Placement::Worktree, step.id(), command_str, lock_wait_limit).await
}

/// Runs `command_str` as the check of the step `id`, with the limits of `context`.
async fn run_command_check(
    context: &CheckContext<'_>,
    placement: Placement<'_>,
    id: ItemId,
    command_str: &str,
    lock_wait_limit: Duration,
) -> Result<JudgementResult, CheckError> {
    let start = Instant::now();
    if refuse_command(command_str, context.check_refuse) {
        return Ok(JudgementResult {
            state: JudgementState::Declared,
            check_line: Some(command_str.to_owned()),
            reason: Some("refused gate command".to_owned()),
            duration_ms: 0,
            output_path: None,
            tail: String::new(),
            gate_refused: true,
        });
    }
    if context.check_seconds == 0 {
        return Ok(JudgementResult {
            state: JudgementState::Declared,
            check_line: Some(command_str.to_owned()),
            reason: None,
            duration_ms: 0,
            output_path: None,
            tail: String::new(),
            gate_refused: false,
        });
    }
    let checks_dir = context.task_dir.join("checks");
    if let Err(error) = fs::create_dir_all(&checks_dir).await {
        return failure_without_output(command_str, format!("cannot create checks directory: {error}"), start);
    }

    let record = running_record_path(context.task_dir);
    if let Err(error) = fs::write(&record, b"").await {
        return failure_without_output(
            command_str,
            format!("cannot record the running check in {}: {error}", record.display()),
            start,
        );
    }

    let (log_path, rel_output_path) = match check_log_paths(&checks_dir, context.run, id).await {
        Ok(paths) => paths,
        Err(error) => {
            let reason = remove_running_record(&record, format!("cannot create check log path: {error}")).await;
            return failure_without_output(command_str, reason, start);
        }
    };

    let prepared = match placement {
        Placement::Worktree => prepare_process_spec(context, command_str, &record, log_path.clone()),
        Placement::Verified(_, _) => prepare_verified_process_spec(context, command_str, &record, log_path.clone()),
    };
    let spec = match prepared.and_then(|spec| placement.place(spec)) {
        Ok(spec) => spec,
        Err(error) => {
            let reason = remove_running_record(&record, format!("cannot prepare check command: {error}")).await;
            return failure_without_output(command_str, reason, start);
        }
    };

    // The mark of an earlier attempt must not read as this command's wait. A missing mark is the normal case.
    let lock_mark = lock_mark(context);
    if let Some(mark) = lock_mark
        && let Err(error) = fs::remove_file(mark).await
        && error.kind() != io::ErrorKind::NotFound
    {
        let reason = remove_running_record(
            &record,
            format!("cannot remove the test lock mark {}: {error}", mark.display()),
        )
        .await;
        return failure_without_output(command_str, reason, start);
    }

    // The supervisor appends output, so initialize this attempt's artifact before spawning.
    if let Err(error) = fs::write(&log_path, []).await {
        let reason = remove_running_record(&record, format!("cannot create check output: {error}")).await;
        return failure_without_output(command_str, reason, start);
    }

    let supervisor = Supervisor::new(NonZeroUsize::MIN);
    let process = match supervisor.spawn(&spec).await {
        Ok(proc) => proc,
        Err(error) => {
            let reason = remove_running_record(&record, format!("cannot start check: {error}")).await;
            return Ok(JudgementResult {
                state: JudgementState::Mismatch,
                check_line: Some(command_str.to_owned()),
                reason: Some(reason),
                duration_ms: duration_millis(start.elapsed())?,
                output_path: Some(rel_output_path),
                tail: String::new(),
                gate_refused: false,
            });
        }
    };

    let (state, mut reason) = wait_recorded(process, &record, context.check_seconds, lock_mark, lock_wait_limit).await;
    let tail = resolve_mismatch_tail(state, &log_path, &mut reason).await;
    let duration_ms = duration_millis(start.elapsed())?;

    Ok(JudgementResult {
        state,
        check_line: Some(command_str.to_owned()),
        reason,
        duration_ms,
        output_path: Some(rel_output_path),
        tail,
        gate_refused: false,
    })
}

/// Reports a preparation failure without claiming that an output artifact exists.
fn failure_without_output(command: &str, reason: String, start: Instant) -> Result<JudgementResult, CheckError> {
    Ok(JudgementResult {
        state: JudgementState::Mismatch,
        check_line: Some(command.to_owned()),
        reason: Some(reason),
        duration_ms: duration_millis(start.elapsed())?,
        output_path: None,
        tail: String::new(),
        gate_refused: false,
    })
}

/// Runs the check `check` of a request for a worker in the worker's worktree: a path that must exist, or a command with
/// the limits of a step's check. `id` names the check's output file, the step of the requester's plan the request is for.
///
/// # Errors
/// [`CheckError::DurationOverflow`] if the measured check duration exceeds `u64` milliseconds.
pub async fn execute_request_check(
    context: &CheckContext<'_>,
    id: &ItemId,
    check: &Check,
) -> Result<JudgementResult, CheckError> {
    match check {
        Check::Exists(path) => check_exists(context.worktree, path, check.to_string()).await,
        Check::Command(command) => {
            run_command_check(context, Placement::Worktree, *id, command, CHECK_LOCK_WAIT_LIMIT).await
        }
        Check::Reviewer => Ok(JudgementResult {
            state: JudgementState::Declared,
            check_line: Some(check.to_string()),
            reason: None,
            duration_ms: 0,
            output_path: None,
            tail: String::new(),
            gate_refused: false,
        }),
    }
}

/// What a request's check found, for the decision about the worker's result: a check that ran and passed, one that failed,
/// one that ran past its limit, or none that could show anything (a check that is only declared: a reviewer's, or a
/// command when `[plan] check_seconds` is `0`).
#[must_use]
pub fn request_check_outcome(result: &JudgementResult) -> CheckOutcome {
    match result.state {
        JudgementState::Confirmed => CheckOutcome::Passed,
        JudgementState::Mismatch
            if result
                .reason
                .as_deref()
                .is_some_and(|reason| reason.starts_with(RAN_PAST)) =>
        {
            CheckOutcome::TimedOut
        }
        JudgementState::Mismatch => CheckOutcome::Failed,
        JudgementState::Declared if result.gate_refused => CheckOutcome::Failed,
        JudgementState::Declared => CheckOutcome::Absent,
    }
}

/// What the reason of a check that ran past its limit starts with.
const RAN_PAST: &str = "ran past ";

/// First words of Cargo progress lines emitted while building before any test runs.
///
/// Output lines starting with `Finished`, `Running`, `Doc-tests`, `warning`, `error`, or anything
/// else are intentionally excluded so that timeouts after compilation or with compiler diagnostics
/// remain mismatches.
const CARGO_BUILD_WORDS: &[&str] = &[
    "Compiling",
    "Checking",
    "Downloading",
    "Downloaded",
    "Blocking",
    "Updating",
    "Locking",
    "Adding",
    "Building",
];

/// Reclassifies a step-check timeout whose tail shows only Cargo build progress lines as
/// [`JudgementState::Declared`] so it does not send the run back.
///
/// A declared step is not judged again until it changes (`steps_to_judge_with`), and the gate judges the commit.
/// A timeout with a compiler error or a warning in its tail stays a mismatch.
pub fn declare_build_timeout(result: &mut JudgementResult) {
    if result.state != JudgementState::Mismatch {
        return;
    }
    let Some(reason) = result.reason.as_deref() else {
        return;
    };
    if !reason.starts_with(RAN_PAST) {
        return;
    }
    let mut has_non_empty_line = false;
    for line in result.tail.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        has_non_empty_line = true;
        let is_build_line = CARGO_BUILD_WORDS
            .iter()
            .any(|word| trimmed.strip_prefix(word).is_some_and(|rest| rest.starts_with(' ')));
        if !is_build_line {
            return;
        }
    }
    if !has_non_empty_line {
        return;
    }
    let new_reason = format!("not judged: the build {reason}; the gate judges the commit");
    result.state = JudgementState::Declared;
    result.reason = Some(new_reason);
    result.tail = String::new();
}

/// Executes the check for `step` within `context`.
///
/// # Errors
/// [`CheckError::DurationOverflow`] if check duration calculation overflows.
pub async fn execute_step_check(context: &CheckContext<'_>, step: &Step) -> Result<JudgementResult, CheckError> {
    let check = step.check();
    let Some(check) = check else {
        return Ok(JudgementResult {
            state: JudgementState::Declared,
            check_line: None,
            reason: None,
            duration_ms: 0,
            output_path: None,
            tail: String::new(),
            gate_refused: false,
        });
    };

    match check {
        Check::Reviewer => Ok(JudgementResult {
            state: JudgementState::Declared,
            check_line: Some("reviewer".to_owned()),
            reason: None,
            duration_ms: 0,
            output_path: None,
            tail: String::new(),
            gate_refused: false,
        }),
        Check::Command(cmd) => {
            let is_refused = refuse_command(cmd, context.check_refuse);
            Ok(JudgementResult {
                state: JudgementState::Declared,
                check_line: Some(cmd.clone()),
                reason: if is_refused {
                    Some("refused gate command".to_owned())
                } else {
                    None
                },
                duration_ms: 0,
                output_path: None,
                tail: String::new(),
                gate_refused: is_refused,
            })
        }
        Check::Exists(repo_path) => check_exists(context.worktree, repo_path, check.to_string()).await,
    }
}

/// Runs the check `check` of the step or request `id` in `checkout`, the verification checkout of the commit it judges:
/// a command confined by the checkout's sandbox, a path read from the checkout's files, or a reviewer's check that is
/// only declared.
///
/// # Errors
/// [`CheckError`] when the command cannot be started, recorded or confined, or when its duration overflows.
pub async fn execute_verified_request_check(
    context: &CheckContext<'_>,
    checkout: &crate::verification::VerificationCheckout,
    agent_binary_dir: &AbsolutePath,
    id: &ItemId,
    check: &Check,
) -> Result<JudgementResult, CheckError> {
    match check {
        Check::Exists(path) => check_exists(checkout.checkout().as_path(), path, check.to_string()).await,
        Check::Command(command) => {
            run_command_check(
                context,
                Placement::Verified(checkout, agent_binary_dir),
                *id,
                command,
                CHECK_LOCK_WAIT_LIMIT,
            )
            .await
        }
        Check::Reviewer => Ok(JudgementResult {
            state: JudgementState::Declared,
            check_line: Some(check.to_string()),
            reason: None,
            duration_ms: 0,
            output_path: None,
            tail: String::new(),
            gate_refused: false,
        }),
    }
}

/// Runs the command check of `step`, `command_str`, in `checkout`, confined by its sandbox, as
/// [`execute_command_check`] runs it in the live worktree.
///
/// # Errors
/// [`CheckError`] when the command cannot be started, recorded or confined, or when its duration overflows.
pub async fn execute_verified_command_check(
    context: &CheckContext<'_>,
    checkout: &crate::verification::VerificationCheckout,
    agent_binary_dir: &AbsolutePath,
    step: &Step,
    command_str: &str,
    lock_wait_limit: Duration,
) -> Result<JudgementResult, CheckError> {
    run_command_check(
        context,
        Placement::Verified(checkout, agent_binary_dir),
        step.id(),
        command_str,
        lock_wait_limit,
    )
    .await
}

/// Runs the check of `step` in `checkout`, the verification checkout of the commit it judges.
///
/// A command runs in the checkout, confined by its sandbox; an `exists` check reads the checkout's files. Checks that
/// the daemon does not run are judged as [`execute_step_check`] judges them.
///
/// # Errors
/// [`CheckError`] when the command cannot be started, recorded or confined, or when its duration overflows.
pub async fn execute_verified_step_check(
    context: &CheckContext<'_>,
    checkout: &crate::verification::VerificationCheckout,
    agent_binary_dir: &AbsolutePath,
    step: &Step,
) -> Result<JudgementResult, CheckError> {
    match step.check() {
        Some(check) => execute_verified_request_check(context, checkout, agent_binary_dir, &step.id(), check).await,
        None => execute_step_check(context, step).await,
    }
}

/// Ends the process group of a command check that a daemon which died left running in `task_dir`, when the recorded
/// process start time still matches `/proc/<pid>/stat`, and removes its record.
///
/// # Errors
/// [`CheckError`] when the record cannot be read, does not hold `<pid> <start_ticks>`, or its group cannot be ended.
pub fn recover_checks(task_dir: &Path) -> Result<Option<NonZeroU32>, CheckError> {
    let path = running_record_path(task_dir);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => return Err(CheckError::RecordRead { path, source }),
    };
    let trimmed = text.trim();
    if trimmed.is_empty() {
        // An empty record means the previous daemon died between pre-creating `checks/running` and the child shell's
        // atomic rename. Because the child shell verifies `[ -f "$rec" ]` and checks that its spawning daemon
        // (`/proc/$dpid/stat`, start ticks `$dticks`) is still alive both before and after moving `running.child` into
        // place (removing `running` and exiting 125 without `exec`ing the command if the daemon died), removing the
        // empty pre-spawn file here leaves no unrecorded command able to start.
        std::fs::remove_file(&path).map_err(|source| CheckError::RecordRemove { path, source })?;
        return Ok(None);
    }
    let mut parts = trimmed.split_whitespace();
    let pid_text = parts.next().unwrap_or("");
    let id = pid_text
        .parse::<NonZeroU32>()
        .map_err(|source| CheckError::RecordInvalid {
            path: path.clone(),
            text: trimmed.to_owned(),
            source,
        })?;
    let ticks_text = parts.next().unwrap_or("invalid");
    let recorded_ticks = ticks_text.parse::<u64>().map_err(|source| CheckError::RecordInvalid {
        path: path.clone(),
        text: trimmed.to_owned(),
        source,
    })?;
    if let Some(extra) = parts.next() {
        let Err(source) = extra.parse::<u32>() else {
            let Err(source) = "invalid".parse::<u32>() else {
                return Ok(None);
            };
            return Err(CheckError::RecordInvalid {
                path,
                text: trimmed.to_owned(),
                source,
            });
        };
        return Err(CheckError::RecordInvalid {
            path,
            text: trimmed.to_owned(),
            source,
        });
    }
    let current_ticks = process_start_ticks(id.get()).map_err(|source| CheckError::RecordRead {
        path: path.clone(),
        source,
    })?;
    let group_matches = match current_ticks {
        Some(ticks) => ticks == recorded_ticks,
        None => process_group_has_member_since(id.get(), recorded_ticks).map_err(|source| CheckError::RecordRead {
            path: path.clone(),
            source,
        })?,
    };
    if !group_matches {
        std::fs::remove_file(&path).map_err(|source| CheckError::RecordRemove { path, source })?;
        return Ok(None);
    }
    let raw = i32::try_from(id.get()).map_err(|source| CheckError::RecordOutOfRange { pid: id.get(), source })?;
    let group = rustix::process::Pid::from_raw(raw).ok_or(CheckError::RecordNotGroup { pid: id.get() })?;
    crate::process::signal_group(group, crate::process::GroupSignal::Kill).map_err(|source| CheckError::RecordEnd {
        group: id.get(),
        source,
    })?;
    std::fs::remove_file(&path).map_err(|source| CheckError::RecordRemove { path, source })?;
    Ok(Some(id))
}
