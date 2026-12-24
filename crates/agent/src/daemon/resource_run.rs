//! Daemon-side execution of `agent resource run`: waits for the device lock, runs the command in the task's worktree
//! under derived sandbox rules with the device writable, and releases the lock when done.

use std::io::ErrorKind;
use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
use std::process::Stdio;
use std::str::FromStr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use agent_core::config::{AbsolutePath, CheckName};
use agent_core::decide::resources::{Acquisition, Caller, Limits, Use};
use agent_core::ids::TaskId;
use agent_core::protocol::{Failure, FailureKind, Reply, ResourceOutcome, ResourceRunResult};
use agent_core::state::Timestamp;
use agent_runtime::clock::SharedClock;
use tokio::sync::oneshot;

use super::resources::Board;

/// Poll interval while waiting in line for a held device.
const POLL: Duration = Duration::from_millis(200);

/// Inputs for one `agent resource run` job.
pub(super) struct Job {
    /// Requesting task.
    pub(super) task: TaskId,
    /// Declared `[resources.NAME]`.
    pub(super) name: CheckName,
    /// Command and arguments (executed directly, no shell).
    pub(super) command: Vec<String>,
    /// Task worktree used as working directory.
    pub(super) worktree: AbsolutePath,
    /// Task directory for `resource-<n>.log`.
    pub(super) task_dir: PathBuf,
    /// Daemon-owned directory (`AGENTS_HOME/resources`) for derived sandbox rules.
    pub(super) resources_dir: PathBuf,
    /// Task's `sandbox-rules.json`, if present.
    pub(super) base_rules: PathBuf,
    /// Device paths granted writable in the derived rules only.
    pub(super) devices: Vec<PathBuf>,
    /// Shared device lock board.
    pub(super) board: Arc<Board>,
    /// Daemon clock.
    pub(super) clock: SharedClock,
    /// Reply channel back to the client.
    pub(super) reply: oneshot::Sender<Result<Reply, Failure>>,
}

/// Runs `job` and sends its reply to the client.
pub(super) async fn run(job: Job) {
    let answer = carry_out(&job).await;
    if job.reply.send(answer).is_err() {
        tracing::debug!(task = %job.task, "resource run client disconnected before reply");
    }
}

/// Acquires the lock (waiting if needed), executes the command, and always releases the lock.
async fn carry_out(job: &Job) -> Result<Reply, Failure> {
    let at = Timestamp::now(&job.clock).map_err(|e| internal(&e))?;
    let caller = Caller {
        task: job.task.clone(),
        what: Use::Command(job.command.join(" ")),
        at,
    };
    match job.board.acquire(&job.name, caller.clone()) {
        Err(refusal) => return Ok(refused(refusal.to_string())),
        Ok(Acquisition::Holds | Acquisition::AlreadyHolds) => {}
        Ok(Acquisition::Waits { .. } | Acquisition::AlreadyWaits) => {
            let Some(limits) = job.board.limits(&job.name) else {
                return Err(internal(&"declared resource has no limits"));
            };
            if let Some(reason) = wait_in_line(job, &caller, limits).await? {
                return Ok(refused(reason));
            }
        }
    }
    let Some(limits) = job.board.limits(&job.name) else {
        return Err(internal(&"declared resource has no limits"));
    };
    let ran = execute(job, limits).await;
    let released_at = match Timestamp::now(&job.clock) {
        Ok(now) => now,
        Err(error) => {
            // Fall back to the acquisition timestamp so the lock is always released even if the clock fails.
            tracing::warn!(task = %job.task, %error, "clock failed when releasing resource lock");
            caller.at
        }
    };
    if let Err(error) = job.board.release(&job.name, &job.task, released_at) {
        tracing::warn!(task = %job.task, %error, "failed to release resource lock");
    }
    ran.map(|result| Reply::ResourceRun { result })
}

/// Polls until `caller` holds the lock or `limits.wait()` elapses.
async fn wait_in_line(job: &Job, caller: &Caller, limits: Limits) -> Result<Option<String>, Failure> {
    let started = Instant::now();
    loop {
        tokio::time::sleep(POLL).await;
        let acq = job.board.acquire(&job.name, caller.clone()).map_err(|e| internal(&e))?;
        if matches!(acq, Acquisition::Holds | Acquisition::AlreadyHolds) {
            return Ok(None);
        }
        if started.elapsed() >= limits.wait() {
            let still_waiting = job.board.leave(&job.name, &job.task).map_err(|e| internal(&e))?;
            return Ok(still_waiting.then(|| {
                format!(
                    "waited {} seconds for resource {}, held by another task; try again when free",
                    limits.wait().as_secs(),
                    job.name
                )
            }));
        }
    }
}

/// Runs the command under `agent sandbox-exec --rules <derived>`, enforcing `limits.hold()`.
async fn execute(job: &Job, limits: Limits) -> Result<ResourceRunResult, Failure> {
    let (number, log_path, log_file) = create_log(job).await?;
    let rules = write_rules(job, number).await?;
    let exe = std::env::current_exe().map_err(|e| internal(&e))?;
    let stderr_file = log_file.try_clone().map_err(|e| internal(&e))?;
    let mut child = tokio::process::Command::new(exe)
        .args(["sandbox-exec", "--rules"])
        .arg(&rules)
        .arg("--")
        .args(&job.command)
        .current_dir(job.worktree.as_path())
        .stdin(Stdio::null())
        .stdout(Stdio::from(log_file))
        .stderr(Stdio::from(stderr_file))
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| internal(&format!("cannot start {:?}: {e}", job.command)))?;
    let outcome = match tokio::time::timeout(limits.hold(), child.wait()).await {
        Ok(status) => {
            let status = status.map_err(|e| internal(&e))?;
            let code = status.code().unwrap_or_else(|| status.signal().map_or(1, |s| 128 + s));
            ResourceOutcome::Exited { code }
        }
        Err(_elapsed) => {
            if let Err(error) = child.kill().await {
                tracing::warn!(task = %job.task, %error, "failed to kill timed-out resource command");
            }
            ResourceOutcome::TimedOut
        }
    };
    let log = AbsolutePath::from_str(&log_path.display().to_string()).map_err(|e| internal(&e))?;
    Ok(ResourceRunResult {
        outcome,
        log: Some(log),
    })
}

/// Atomically creates the next unused `tasks/<task>/resource-<n>.log`.
async fn create_log(job: &Job) -> Result<(u32, PathBuf, std::fs::File), Failure> {
    for number in 1_u32.. {
        let path = job.task_dir.join(format!("resource-{number}.log"));
        match tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .await
        {
            Ok(file) => return Ok((number, path, file.into_std().await)),
            Err(err) if err.kind() == ErrorKind::AlreadyExists => {}
            Err(err) => return Err(internal(&format!("cannot create log: {err}"))),
        }
    }
    Err(internal(&"no resource log number is free"))
}

/// Writes `AGENTS_HOME/resources/<task>-<n>.json` from the task's sandbox rules plus device paths.
async fn write_rules(job: &Job, number: u32) -> Result<PathBuf, Failure> {
    let mut rules = match tokio::fs::read_to_string(&job.base_rules).await {
        Ok(text) => serde_json::from_str::<serde_json::Value>(&text).map_err(|e| internal(&e))?,
        Err(err) if err.kind() == ErrorKind::NotFound => serde_json::json!({
            "version": agent_core::sandbox::SANDBOX_RULES_VERSION,
            "writable": [job.worktree.as_path()],
            "readable": null,
            "scopes": [],
            "connectable": [],
        }),
        Err(err) => return Err(internal(&err)),
    };
    let writable = rules
        .get_mut("writable")
        .and_then(serde_json::Value::as_array_mut)
        .ok_or_else(|| internal(&"task sandbox rules have no writable list"))?;
    for device in &job.devices {
        let text = device.display().to_string();
        if !writable.iter().any(|entry| entry.as_str() == Some(text.as_str())) {
            writable.push(serde_json::Value::String(text));
        }
    }
    let text = serde_json::to_string_pretty(&rules).map_err(|e| internal(&e))?;
    tokio::fs::create_dir_all(&job.resources_dir)
        .await
        .map_err(|e| internal(&e))?;
    let path = job.resources_dir.join(format!("{}-{number}.json", job.task));
    tokio::fs::write(&path, text).await.map_err(|e| internal(&e))?;
    Ok(path)
}

/// Builds a refused `Reply::ResourceRun`.
fn refused(reason: String) -> Reply {
    Reply::ResourceRun {
        result: ResourceRunResult {
            outcome: ResourceOutcome::Refused { reason },
            log: None,
        },
    }
}

/// Wraps an unexpected daemon error as [`FailureKind::Internal`].
fn internal(error: &dyn std::fmt::Display) -> Failure {
    Failure {
        kind: FailureKind::Internal,
        message: format!("the resource run failed: {error}"),
    }
}
