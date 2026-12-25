//! Daemon-side execution of `agent resource run`: waits for the device lock, runs the command in the task's worktree
//! under daemon-owned sandbox rules with the device writable, and releases the lock when done.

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
use rustix::io::Errno;
use rustix::process::{Pid, Signal, kill_process_group};
use tokio::sync::oneshot;

use super::resources::Board;

/// Poll interval while waiting in line for a held device.
const POLL: Duration = Duration::from_millis(200);
/// Environment variables forwarded from the daemon to the resource command.
const SAFE_ENV: [&str; 3] = ["PATH", "HOME", "TMPDIR"];

/// Inputs for one `agent resource run` job.
pub(super) struct Job {
    /// Daemon home directory (`AGENTS_HOME`).
    pub(super) home_root: PathBuf,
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
    /// Daemon-owned base sandbox rules file outside the task directory.
    pub(super) base_rules: PathBuf,
    /// Whether the task runs under a Landlock sandbox (`mode != off`).
    pub(super) sandboxed: bool,
    /// Device paths granted writable in the derived rules only.
    pub(super) devices: Vec<PathBuf>,
    /// Shared device lock board.
    pub(super) board: Arc<Board>,
    /// Daemon clock.
    pub(super) clock: SharedClock,
    /// Reply channel back to the client.
    pub(super) reply: oneshot::Sender<Result<Reply, Failure>>,
}

/// Kills the command's process group on drop or explicit stop so child processes cannot outlive the lock.
struct ProcessGroup(Option<Pid>);

impl ProcessGroup {
    /// Sends `SIGKILL` to the whole process group, if not already stopped.
    fn kill(&mut self) {
        let Some(pid) = self.0.take() else { return };
        if let Err(error) = kill_process_group(pid, Signal::KILL)
            && error != Errno::SRCH
        {
            tracing::warn!(%error, "cannot stop resource command process group");
        }
    }
}

impl Drop for ProcessGroup {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Runs `job` and sends its reply to the client if still connected.
pub(super) async fn run(mut job: Job) {
    if let Some(answer) = carry_out(&mut job).await
        && job.reply.send(answer).is_err()
    {
        tracing::debug!(task = %job.task, "resource run client disconnected before reply");
    }
}

/// Acquires the lock (waiting if needed), executes the command, and always releases the lock.
async fn carry_out(job: &mut Job) -> Option<Result<Reply, Failure>> {
    let at = match Timestamp::now(&job.clock) {
        Ok(at) => at,
        Err(error) => return Some(Err(internal(&error))),
    };
    let caller = Caller {
        task: job.task.clone(),
        what: Use::Command(job.command.join(" ")),
        at,
    };
    let Some(limits) = job.board.limits(&job.name) else {
        return Some(match job.board.acquire(&job.name, caller) {
            Err(refusal) => Ok(refused(refusal.to_string())),
            Ok(_) => Err(internal(&"declared resource has no limits")),
        });
    };
    match job.board.acquire(&job.name, caller.clone()) {
        Err(refusal) => return Some(Ok(refused(refusal.to_string()))),
        Ok(acq @ (Acquisition::AlreadyHolds | Acquisition::AlreadyWaits)) => {
            let state = if matches!(acq, Acquisition::AlreadyHolds) {
                "already holds"
            } else {
                "is already waiting for"
            };
            return Some(Ok(refused(format!("task {} {state} resource {}", job.task, job.name))));
        }
        Ok(Acquisition::Holds) => {}
        Ok(Acquisition::Waits { .. }) => match wait_in_line(job, &caller, limits).await {
            Ok(Some(None)) => {}
            Ok(Some(Some(reason))) => return Some(Ok(refused(reason))),
            Ok(None) => return None,
            Err(failure) => return Some(Err(failure)),
        },
    }
    if job.reply.is_closed() {
        release_lock(job, caller.at);
        return None;
    }
    let ran = execute(job, limits).await;
    release_lock(job, caller.at);
    ran.transpose().map(|r| r.map(|result| Reply::ResourceRun { result }))
}

/// Polls until `caller` holds the lock (`Some(None)`), `limits.wait()` elapses (`Some(Some(reason))`), or disconnect (`None`).
async fn wait_in_line(job: &mut Job, caller: &Caller, limits: Limits) -> Result<Option<Option<String>>, Failure> {
    let started = Instant::now();
    loop {
        tokio::select! {
            () = tokio::time::sleep(POLL) => {}
            () = job.reply.closed() => {
                leave_or_release(job, caller.at);
                return Ok(None);
            }
        }
        let acq = job.board.acquire(&job.name, caller.clone()).map_err(|e| internal(&e))?;
        if matches!(acq, Acquisition::Holds | Acquisition::AlreadyHolds) {
            return Ok(Some(None));
        }
        if started.elapsed() >= limits.wait() {
            leave_or_release(job, caller.at);
            return Ok(Some(Some(format!(
                "waited {} seconds for resource {}, held by another task; try again when free",
                limits.wait().as_secs(),
                job.name
            ))));
        }
    }
}

/// Leaves the wait queue, or releases the lock if the task was promoted between polls.
fn leave_or_release(job: &Job, fallback_at: Timestamp) {
    match job.board.leave(&job.name, &job.task) {
        Ok(true) => {}
        Ok(false) => release_lock(job, fallback_at),
        Err(error) => tracing::warn!(task = %job.task, %error, "failed to leave resource queue"),
    }
}

/// Releases the resource lock held by `job.task`.
fn release_lock(job: &Job, fallback_at: Timestamp) {
    let at = Timestamp::now(&job.clock).unwrap_or_else(|error| {
        // Fall back to the acquisition timestamp so the lock is always released even if the clock fails.
        tracing::warn!(task = %job.task, %error, "clock failed when releasing resource lock");
        fallback_at
    });
    if let Err(error) = job.board.release(&job.name, &job.task, at) {
        tracing::warn!(task = %job.task, %error, "failed to release resource lock");
    }
}

/// Runs the command under derived sandbox rules (or directly when unsandboxed), enforcing `limits.hold()`.
async fn execute(job: &mut Job, limits: Limits) -> Result<Option<ResourceRunResult>, Failure> {
    let base_rules = if job.sandboxed {
        match tokio::fs::read_to_string(&job.base_rules).await {
            Ok(text) => Some(serde_json::from_str::<serde_json::Value>(&text).map_err(|e| internal(&e))?),
            Err(err) if err.kind() == ErrorKind::NotFound => {
                let reason = format!("task {} has no daemon sandbox rules", job.task);
                return Ok(Some(ResourceRunResult {
                    outcome: ResourceOutcome::Refused { reason },
                    log: None,
                }));
            }
            Err(err) => return Err(internal(&err)),
        }
    } else {
        None
    };
    let (number, log_path, log_file) = create_log(job).await?;
    let mut cmd = build_command(job, number, base_rules).await?;
    let stderr_file = log_file.try_clone().map_err(|e| internal(&e))?;
    let mut child = cmd
        .current_dir(job.worktree.as_path())
        .stdin(Stdio::null())
        .stdout(Stdio::from(log_file))
        .stderr(Stdio::from(stderr_file))
        .process_group(0)
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| internal(&format!("cannot start {:?}: {e}", job.command)))?;
    let mut group = ProcessGroup(child.id().and_then(|id| i32::try_from(id).ok()).and_then(Pid::from_raw));
    let outcome = tokio::select! {
        status = child.wait() => {
            group.kill();
            let status = status.map_err(|e| internal(&e))?;
            ResourceOutcome::Exited { code: status.code().unwrap_or_else(|| status.signal().map_or(1, |s| 128 + s)) }
        }
        () = tokio::time::sleep(limits.hold()) => {
            group.kill();
            if let Err(error) = child.wait().await {
                tracing::warn!(task = %job.task, %error, "failed to reap timed-out resource command");
            }
            ResourceOutcome::TimedOut
        }
        () = job.reply.closed() => {
            group.kill();
            if let Err(error) = child.wait().await {
                tracing::warn!(task = %job.task, %error, "failed to reap cancelled resource command");
            }
            return Ok(None);
        }
    };
    let log = AbsolutePath::from_str(&log_path.display().to_string()).map_err(|e| internal(&e))?;
    Ok(Some(ResourceRunResult {
        outcome,
        log: Some(log),
    }))
}

/// Builds the command (wrapped with `agent sandbox-exec` when sandboxed) with a minimal environment.
async fn build_command(
    job: &Job,
    number: u32,
    base_rules: Option<serde_json::Value>,
) -> Result<tokio::process::Command, Failure> {
    let mut cmd = if let Some(rules_json) = base_rules {
        let rules = write_rules(job, number, rules_json).await?;
        let mut cmd = tokio::process::Command::new(std::env::current_exe().map_err(|e| internal(&e))?);
        cmd.args(["sandbox-exec", "--rules"])
            .arg(&rules)
            .arg("--")
            .args(&job.command);
        cmd
    } else {
        let (program, args) = job
            .command
            .split_first()
            .ok_or_else(|| internal(&"empty resource command"))?;
        let mut cmd = tokio::process::Command::new(program);
        cmd.args(args);
        cmd
    };
    cmd.env_clear();
    for key in SAFE_ENV {
        if let Some(value) = std::env::var_os(key) {
            cmd.env(key, value);
        }
    }
    cmd.env("PWD", job.worktree.as_path())
        .env("AGENTS_HOME", &job.home_root)
        .env("AGENT_RUN_TASK", job.task.as_str());
    Ok(cmd)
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

/// Writes `AGENTS_HOME/resources/<task>-<n>.json` from `rules` plus device paths.
async fn write_rules(job: &Job, number: u32, mut rules: serde_json::Value) -> Result<PathBuf, Failure> {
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
