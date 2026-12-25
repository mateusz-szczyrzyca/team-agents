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
use agent_core::decide::resources::{Acquisition, Caller, Limits, Release, Use};
use agent_core::ids::TaskId;
use agent_core::log::LogEvent;
use agent_core::protocol::{Failure, FailureKind, Reply, ResourceOutcome, ResourceRunResult};
use agent_core::state::Timestamp;
use agent_runtime::clock::SharedClock;
use agent_runtime::store::Home;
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
    /// Daemon home directory layout (`AGENTS_HOME`).
    pub(super) home: Home,
    /// Requesting task.
    pub(super) task: TaskId,
    /// Declared `[resources.NAME]`.
    pub(super) name: CheckName,
    /// Command and arguments (executed directly, no shell).
    pub(super) command: Vec<String>,
    /// Task worktree used as working directory.
    pub(super) worktree: PathBuf,
    /// Whether the task runs under a Landlock sandbox (`mode != off`).
    pub(super) sandboxed: bool,
    /// Shared device lock board.
    pub(super) board: Arc<Board>,
    /// Daemon clock.
    pub(super) clock: SharedClock,
    /// Reply channel back to the client.
    pub(super) reply: oneshot::Sender<Result<Reply, Failure>>,
}

/// Whether releasing a resource lock should emit [`LogEvent::ResourceReleased`].
#[derive(Clone, Copy)]
enum LogRelease {
    /// Emit `resource_released` (only on the path where `resource_acquired` was emitted).
    Emit,
    /// Release silently (for a waiter promoted between polls before `resource_acquired` was emitted).
    Silent,
}

/// Releases the resource lock and records [`LogEvent::ResourceReleased`] on drop, including when the task is aborted.
pub(super) struct LockGuard {
    /// Shared device lock board.
    pub(super) board: Arc<Board>,
    /// Daemon clock used to compute the held duration.
    pub(super) clock: SharedClock,
    /// Held resource name.
    pub(super) name: CheckName,
    /// Task holding the resource.
    pub(super) task: TaskId,
    /// Acquisition timestamp used if the clock fails on release.
    pub(super) fallback_at: Timestamp,
}

impl Drop for LockGuard {
    fn drop(&mut self) {
        release_lock(
            &self.board,
            &self.clock,
            &self.name,
            &self.task,
            self.fallback_at,
            LogRelease::Emit,
        );
    }
}

/// Kills the command's process group and removes any derived rules file on drop.
struct RunGuard {
    /// Child process group leader, if still running.
    pid: Option<Pid>,
    /// Derived rules file under `AGENTS_HOME/resources/`, if created.
    rules: Option<PathBuf>,
}

impl RunGuard {
    /// Sends `SIGKILL` to the whole process group, if not already stopped.
    fn kill(&mut self) {
        let Some(pid) = self.pid.take() else { return };
        if let Err(error) = kill_process_group(pid, Signal::KILL)
            && error != Errno::SRCH
        {
            tracing::warn!(%error, "cannot stop resource command process group");
        }
    }
}

impl Drop for RunGuard {
    fn drop(&mut self) {
        self.kill();
        if let Some(path) = self.rules.take()
            && let Err(error) = std::fs::remove_file(&path)
            && error.kind() != ErrorKind::NotFound
        {
            tracing::warn!(path = %path.display(), %error, "cannot remove derived resource rules");
        }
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
    let acquisition = match job.board.acquire(&job.name, caller.clone()) {
        Ok(acquisition) => acquisition,
        Err(refusal) => return Some(Ok(refused(refusal.to_string()))),
    };
    let Some(limits) = job.board.limits(&job.name) else {
        return Some(Err(internal(&"declared resource has no limits")));
    };
    match acquisition {
        Acquisition::AlreadyHolds => {
            return Some(Ok(refused(format!(
                "task {} already holds resource {}",
                job.task, job.name
            ))));
        }
        Acquisition::AlreadyWaits => {
            return Some(Ok(refused(format!(
                "task {} is already waiting for resource {}",
                job.task, job.name
            ))));
        }
        Acquisition::Holds => {}
        Acquisition::Waits { .. } => match wait_in_line(job, &caller, limits).await {
            Ok(Some(None)) => {}
            Ok(Some(Some(reason))) => return Some(Ok(refused(reason))),
            Ok(None) => return None,
            Err(failure) => return Some(Err(failure)),
        },
    }
    tracing::info!(
        event = LogEvent::ResourceAcquired.as_str(),
        resource = job.name.as_str(),
        task = %job.task,
        command = %job.command.join(" "),
        "acquired shared resource lock"
    );
    let lock_guard = LockGuard {
        board: Arc::clone(&job.board),
        clock: job.clock.clone(),
        name: job.name.clone(),
        task: job.task.clone(),
        fallback_at: caller.at,
    };
    if job.reply.is_closed() {
        return None;
    }
    let ran = execute(job, limits).await;
    drop(lock_guard);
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
            let secs = limits.wait().as_secs();
            tracing::warn!(
                event = LogEvent::ResourceWaitRefused.as_str(),
                resource = job.name.as_str(),
                task = %job.task,
                wait_minutes = secs / 60,
                "refused shared resource wait after limit elapsed"
            );
            let reason = format!(
                "waited {secs} seconds for resource {}, held by another task; try again when free",
                job.name
            );
            return Ok(Some(Some(reason)));
        }
    }
}

/// Leaves `name`'s wait queue for `task`, or releases the lock silently if promoted between polls.
pub(super) fn leave_or_release_for(
    board: &Board,
    clock: &SharedClock,
    name: &CheckName,
    task: &TaskId,
    fallback_at: Timestamp,
) {
    match board.leave(name, task) {
        Ok(true) => {}
        Ok(false) => release_lock(board, clock, name, task, fallback_at, LogRelease::Silent),
        Err(error) => tracing::warn!(task = %task, %error, "failed to leave resource queue"),
    }
}

/// Leaves the wait queue, or releases the lock silently if the task was promoted between polls.
fn leave_or_release(job: &Job, fallback_at: Timestamp) {
    leave_or_release_for(&job.board, &job.clock, &job.name, &job.task, fallback_at);
}

/// Releases the resource lock held by `task` and logs [`LogEvent::ResourceReleased`] when `log` is [`LogRelease::Emit`].
fn release_lock(
    board: &Board,
    clock: &SharedClock,
    name: &CheckName,
    task: &TaskId,
    fallback_at: Timestamp,
    log: LogRelease,
) {
    let at = Timestamp::now(clock).unwrap_or_else(|error| {
        // Fall back to the acquisition timestamp so the lock is always released even if the clock fails.
        tracing::warn!(%task, %error, "clock failed when releasing resource lock");
        fallback_at
    });
    match board.release(name, task, at) {
        Ok(Release::Released { held_for, .. }) => match log {
            LogRelease::Emit => tracing::info!(
                event = LogEvent::ResourceReleased.as_str(),
                resource = name.as_str(),
                %task,
                held_seconds = held_for.as_secs(),
                "released shared resource lock"
            ),
            LogRelease::Silent => {}
        },
        Ok(Release::NotHeld) => {}
        Err(error) => tracing::warn!(%task, %error, "failed to release resource lock"),
    }
}

/// Runs the command under derived sandbox rules (or directly when unsandboxed), enforcing `limits.hold()`.
async fn execute(job: &mut Job, limits: Limits) -> Result<Option<ResourceRunResult>, Failure> {
    let base_rules = if job.sandboxed {
        match tokio::fs::read_to_string(job.home.resource_base_rules_file(&job.task)).await {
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
    let (mut cmd, rules) = build_command(job, number, base_rules).await?;
    let mut guard = RunGuard { pid: None, rules };
    let stderr_file = log_file.try_clone().map_err(|e| internal(&e))?;
    let mut child = cmd
        .current_dir(&job.worktree)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log_file))
        .stderr(Stdio::from(stderr_file))
        .process_group(0)
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| internal(&format!("cannot start {:?}: {e}", job.command)))?;
    guard.pid = child.id().and_then(|id| i32::try_from(id).ok()).and_then(Pid::from_raw);
    let outcome = tokio::select! {
        status = child.wait() => {
            guard.kill();
            let status = status.map_err(|e| internal(&e))?;
            Some(ResourceOutcome::Exited { code: status.code().unwrap_or_else(|| status.signal().map_or(1, |s| 128 + s)) })
        }
        () = tokio::time::sleep(limits.hold()) => Some(ResourceOutcome::TimedOut),
        () = job.reply.closed() => None,
    };
    if !matches!(outcome, Some(ResourceOutcome::Exited { .. })) {
        guard.kill();
        if let Err(error) = child.wait().await {
            tracing::warn!(task = %job.task, %error, "failed to reap stopped resource command");
        }
    }
    let Some(outcome) = outcome else { return Ok(None) };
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
) -> Result<(tokio::process::Command, Option<PathBuf>), Failure> {
    let (mut cmd, rules) = if let Some(rules_json) = base_rules {
        let rules = write_rules(job, number, rules_json).await?;
        let mut cmd = tokio::process::Command::new(std::env::current_exe().map_err(|e| internal(&e))?);
        cmd.args(["sandbox-exec", "--rules"])
            .arg(&rules)
            .arg("--")
            .args(&job.command);
        (cmd, Some(rules))
    } else {
        let (program, args) = job
            .command
            .split_first()
            .ok_or_else(|| internal(&"empty resource command"))?;
        let mut cmd = tokio::process::Command::new(program);
        cmd.args(args);
        (cmd, None)
    };
    cmd.env_clear();
    for key in SAFE_ENV {
        if let Some(value) = std::env::var_os(key) {
            cmd.env(key, value);
        }
    }
    cmd.env("PWD", &job.worktree)
        .env("AGENTS_HOME", job.home.root())
        .env("AGENT_RUN_TASK", job.task.as_str());
    Ok((cmd, rules))
}

/// Atomically creates the next unused `tasks/<task>/resource-<n>.log`.
async fn create_log(job: &Job) -> Result<(u32, PathBuf, std::fs::File), Failure> {
    let task_dir = job.home.task_dir(&job.task);
    for number in 1_u32.. {
        let path = task_dir.join(format!("resource-{number}.log"));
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
    for device in job.board.devices(&job.name) {
        let text = device.display().to_string();
        if !writable.iter().any(|entry| entry.as_str() == Some(text.as_str())) {
            writable.push(serde_json::Value::String(text));
        }
    }
    let dir = job.home.root().join("resources");
    tokio::fs::create_dir_all(&dir).await.map_err(|e| internal(&e))?;
    let path = dir.join(format!("{}-{number}.json", job.task));
    tokio::fs::write(&path, serde_json::to_string_pretty(&rules).map_err(|e| internal(&e))?)
        .await
        .map_err(|e| internal(&e))?;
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

#[cfg(test)]
mod tests;
