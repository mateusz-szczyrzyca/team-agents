//! Free disk space of the home and the build directories released when it runs short. The measures and removals walk
//! the disk, so they run on the blocking pool; the owner's loop takes their outcomes from `disk_jobs` and acts on them.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use agent_core::config::default_build_dirs;
use agent_core::ids::TaskId;
use agent_core::log::LogEvent;
use agent_core::prompt::{HarnessPrompt, Variables};
use agent_core::protocol::Removal;
use agent_runtime::disk::{
    BuildDirError, DirectorySizeError, FreeSpace, GIBIBYTE, WorktreeUsage, gibibytes_text, largest_worktrees,
    remove_build_directories,
};
use agent_runtime::notify::{Notification, NotifyError};
use agent_runtime::process::error_chain;
use tokio::task::{Id, JoinError};

use super::Owner;
use super::rounds::cleanup::held_by_open_round;

/// The removals that have not ended, of a build directory or of a team's files. A task with one pending is not
/// started: its new run would share the directory that the removal is deleting.
///
/// The reclaim work of a low-space crossing rides on this bookkeeping when it starts its own removals.
#[derive(Debug, Default)]
pub(super) struct PendingRemovals {
    /// The tasks of each removal job that has not ended, by the job's id.
    by_job: HashMap<Id, Vec<TaskId>>,
    /// How many removals of each task have not ended.
    by_task: BTreeMap<TaskId, usize>,
}

impl PendingRemovals {
    /// Records that the removal job `job` of `task` has started.
    pub(super) fn start(&mut self, job: Id, task: &TaskId) {
        self.start_all(job, std::slice::from_ref(task));
    }

    /// Records that the removal job `job`, which removes every task in `tasks`, has started.
    pub(super) fn start_all(&mut self, job: Id, tasks: &[TaskId]) {
        for task in tasks {
            let count = self.by_task.entry(task.clone()).or_insert(0);
            *count = count.saturating_add(1);
        }
        self.by_job.insert(job, tasks.to_vec());
    }

    /// Records that the removal job `job` has ended, whatever its outcome; an unknown job changes nothing.
    pub(super) fn finish(&mut self, job: Id) {
        let Some(tasks) = self.by_job.remove(&job) else {
            return;
        };
        for task in tasks {
            let Some(count) = self.by_task.get_mut(&task) else {
                continue;
            };
            *count = count.saturating_sub(1);
            if *count == 0 {
                self.by_task.remove(&task);
            }
        }
    }

    /// Whether a removal of `task` has started and not ended.
    pub(super) fn contains(&self, task: &TaskId) -> bool {
        self.by_task.contains_key(task)
    }
}

/// What became of one build directory: the bytes released, or the reason it was kept.
pub(super) enum BuildDirOutcome {
    /// The directory is gone, and this many bytes were released (zero when there was none).
    Released {
        /// Bytes of the removed directory.
        bytes: u64,
    },
    /// The directory was kept, with the cause of the refusal or the failure.
    Kept {
        /// The error chain of the refusal or failure.
        reason: String,
    },
}

impl From<Result<u64, BuildDirError>> for BuildDirOutcome {
    /// Converts the result of a removal: `Ok` releases its bytes, `Err` keeps the directory and its cause.
    fn from(result: Result<u64, BuildDirError>) -> Self {
        match result {
            Ok(bytes) => Self::Released { bytes },
            Err(error) => Self::Kept {
                reason: error_chain(&error),
            },
        }
    }
}

/// The reclaim work of the low-space crossing the owner is in: what this crossing has freed so far, the removal jobs
/// it started that have not ended, and the low-space notice those removals hold back, so that the notice can say what
/// was reclaimed.
///
/// The struct turns the two fields of `[disk] reclaim` that the owner's loop keeps (`was_low_space` and the removals)
/// into one place: a crossing is a fall from at or above `disk.low_free_gb` to below it, its work is the removal of the
/// ended reviewers' build directories, and it is over when its removals have ended.
#[derive(Debug, Default)]
pub(super) struct Reclaim {
    /// The bytes freed by the removals of this crossing so far.
    freed_bytes: u64,
    /// How many build directories the removals of this crossing have removed so far.
    build_dirs: u64,
    /// How many teams were removed while this crossing went on, whatever the reason.
    teams: u64,
    /// The removal jobs this crossing started, by the id of the job, until their outcome moves their part of the count
    /// into `freed_bytes` and `build_dirs`.
    starting_jobs: HashSet<Id>,
    /// The low-space notice this crossing holds back until its removals have ended: free space and limit, in whole
    /// gibibytes, measured when the crossing began.
    held_notice: Option<(u64, u64)>,
}

impl Reclaim {
    /// A new crossing begins: the counts and the removals of the previous one are over, whatever is still out. A
    /// notice its removals lost to a fall-back-crossing this quick cannot be made up again: the next crossing's notice
    /// is the one the human gets.
    fn crossing_begins(&mut self, free_gb: u64, limit_gb: u64) {
        *self = Self {
            held_notice: Some((free_gb, limit_gb)),
            ..Self::default()
        };
    }

    /// Moves `outcome` of a removal job of this crossing into the count, and says whether the crossing's work has
    /// ended with this job: the owner then logs the event and sends the notice the removals held back. A job the
    /// crossing does not own changes nothing: its outcome is the ordinary removal bookkeeping's.
    fn target_done(&mut self, job: Id, outcome: &BuildDirOutcome) -> bool {
        if !self.starting_jobs.remove(&job) {
            return false;
        }
        if let BuildDirOutcome::Released { bytes } = outcome {
            self.freed_bytes = self.freed_bytes.saturating_add(*bytes);
            self.build_dirs = self.build_dirs.saturating_add(1);
        }
        self.starting_jobs.is_empty()
    }
}

/// The outcome of disk work that ran off the owner's loop; the loop acts on it when it is ready.
pub(super) enum DiskJob {
    /// The removal of the build directory of `task` ended.
    Target {
        /// The task whose worktree held the directory.
        task: TaskId,
        /// Released bytes, or why the directory was kept.
        outcome: BuildDirOutcome,
    },
    /// The low-space notice is ready to be sent; its list of the largest worktrees was measured off the loop.
    LowSpace {
        /// Free space in whole gibibytes at the crossing.
        free_gb: u64,
        /// The `disk.low_free_gb` threshold in whole gibibytes.
        limit_gb: u64,
        /// The largest worktrees, or why they could not be listed.
        largest: Result<Vec<WorktreeUsage>, DirectorySizeError>,
    },
    /// The files of a removed team are gone: the reply completed with what the deletion freed and left behind, and
    /// the reason of the removal for its log record and notice.
    Removal {
        /// The reply built by the inline half of the removal.
        removal: Box<Removal>,
        /// Why the team was removed.
        reason: String,
    },
}

impl Owner {
    /// Measures the free disk space of the home, records it for `agent status`, and starts the low-space notice when the
    /// space falls below `disk.low_free_gb`. `None` when the space cannot be measured: the caller then starts nothing.
    pub(super) fn check_free_space(&mut self) -> Option<u64> {
        let free_bytes = match self.parts.free_space.free_space_bytes(self.parts.store.home().root()) {
            Ok(bytes) => bytes,
            Err(error) => {
                tracing::warn!(error = %error_chain(&error), "cannot measure free disk space: no run starts until it can be measured");
                return None;
            }
        };
        if let Err(error) = std::fs::write(self.parts.store.home().free_space_file(), free_bytes.to_string()) {
            tracing::warn!(error = %error_chain(&error), "cannot record free disk space for agent status");
        }

        let low_limit_gb = self.parts.settings.config.disk().low_free_gb;
        let is_low = free_bytes < low_limit_gb.saturating_mul(GIBIBYTE);
        if is_low && !self.was_low_space {
            self.was_low_space = true;
            self.start_reclaim_crossing(free_bytes / GIBIBYTE, low_limit_gb);
        } else if !is_low {
            self.was_low_space = false;
        }

        let min_limit_gb = self.parts.settings.config.disk().min_free_gb;
        if free_bytes >= min_limit_gb.saturating_mul(GIBIBYTE) {
            self.was_min_space = false;
        }
        Some(free_bytes)
    }

    /// Removes the configured build directories of `worktree_dir` for `task`'s repository; the outcome is logged by
    /// the loop when the removal ends. Returns the id of the job the removal runs on.
    pub(super) fn remove_target(&mut self, task: &TaskId, worktree_dir: &Path) -> Id {
        let build_dirs = self
            .parts
            .state
            .find_task(task)
            .and_then(|found| {
                self.parts
                    .settings
                    .config_for(found.team.repo())
                    .repo(found.team.repo())
                    .map(|repo| repo.build_dirs.clone())
            })
            .unwrap_or_else(default_build_dirs);
        let home = self.parts.store.home().clone();
        let dir: PathBuf = worktree_dir.to_path_buf();
        let owner_of = task.clone();
        let job = self.disk_jobs.spawn_blocking(move || DiskJob::Target {
            task: owner_of,
            outcome: BuildDirOutcome::from(remove_build_directories(&home, &dir, &build_dirs)),
        });
        self.pending_removals.start(job.id(), task);
        job.id()
    }

    /// Removes the build directory of `task` once its run has ended, when a round closed while the run went on — unless
    /// another open round holds the task by now.
    pub(super) fn release_deferred_target(&mut self, task: &TaskId) {
        let Some(worktree_dir) = self.deferred_targets.remove(task) else {
            return;
        };
        let held_for = self.deferred_rounds.remove(task).filter(|closed| {
            self.parts
                .state
                .find_task(task)
                .is_some_and(|found| held_by_open_round(found.team, task, closed))
        });
        if let Some(closed) = held_for {
            agent_runtime::history::log_decision(
                "build_directory",
                &format!("task={task}, round={closed}"),
                "kept: another open round holds the task",
            );
            return;
        }
        self.remove_target(task, &worktree_dir);
    }

    /// Starts the measure of the largest worktrees for the low-space notice, which is sent when it is ready.
    fn start_low_space_notice(&mut self, free_gb: u64, limit_gb: u64) {
        let home = self.parts.store.home().clone();
        self.disk_jobs.spawn_blocking(move || DiskJob::LowSpace {
            free_gb,
            limit_gb,
            largest: largest_worktrees(&home, 5),
        });
    }

    /// Starts the reclaim work of a fresh low-space crossing: the removal of every ended reviewer's build directory
    /// while `disk.reclaim` is on, so that the notice of the crossing can say what was freed. With `disk.reclaim` off
    /// the crossing does what it has always done, and the notice goes out at once.
    fn start_reclaim_crossing(&mut self, free_gb: u64, limit_gb: u64) {
        if !self.parts.settings.config.disk().reclaim {
            self.start_low_space_notice(free_gb, limit_gb);
            return;
        }
        self.reclaim.crossing_begins(free_gb, limit_gb);
        for (task, worktree_dir) in self.ended_reviewers_with_build_dirs() {
            let job = self.remove_target(&task, &worktree_dir);
            self.reclaim.starting_jobs.insert(job);
        }
        if self.reclaim.starting_jobs.is_empty() {
            self.reclaim_work_ended();
        }
    }

    /// Every reviewer task whose no run is going, whose build directory exists, and whose directory no removal already
    /// under way takes, with the worktree the directory sits in.
    fn ended_reviewers_with_build_dirs(&self) -> Vec<(TaskId, PathBuf)> {
        let home = self.parts.store.home();
        let candidates = self
            .parts
            .state
            .teams()
            .iter()
            .flat_map(|team| {
                let repo = team.repo().clone();
                let build_dirs = self
                    .parts
                    .settings
                    .config_for(&repo)
                    .repo(&repo)
                    .map_or_else(default_build_dirs, |repository| repository.build_dirs.clone());
                team.reviewers()
                    .iter()
                    .map(move |member| (member.task().clone(), repo.clone(), build_dirs.clone()))
            })
            .filter(|(task, _repo, _build_dirs)| {
                !self.pending_removals.contains(task)
                    && self
                        .parts
                        .state
                        .find_task(task)
                        .is_none_or(|found| found.member.current_run().is_none())
            })
            .collect::<Vec<(
                TaskId,
                agent_core::config::RepoName,
                Vec<agent_core::repo_path::RepoPath>,
            )>>();
        candidates
            .into_iter()
            .filter_map(|(task, repo, build_dirs)| {
                let worktree_dir = home.worktree_dir(&repo, &task);
                let sits = build_dirs
                    .iter()
                    .any(|build_dir| worktree_dir.join(build_dir.as_str()).is_dir());
                sits.then_some((task, worktree_dir))
            })
            .collect()
    }

    /// What the crossing's reclaim work freed so far. The notice of the crossing is sent after its removals have
    /// ended, so the notice can carry this.
    fn log_disk_reclaimed(&self) {
        tracing::info!(
            event = LogEvent::DiskReclaimed.as_str(),
            freed_bytes = self.reclaim.freed_bytes,
            build_dirs = self.reclaim.build_dirs,
            teams = self.reclaim.teams,
            "the reclaim work of a low-space crossing has ended"
        );
    }

    /// Ends the reclaim work of a crossing: logs what it freed and sends the notice its removals held back. A call
    /// with the notice already sent changes nothing: the crossing ended the first time its removals were done.
    fn reclaim_work_ended(&mut self) {
        let Some((free_gb, limit_gb)) = self.reclaim.held_notice.take() else {
            return;
        };
        self.log_disk_reclaimed();
        self.start_low_space_notice(free_gb, limit_gb);
    }

    /// Acts on the outcome of a disk job the loop has taken: logs and announces a finished team removal, logs a build
    /// directory removal, sends the low-space notice.
    pub(super) async fn disk_job_done(&mut self, joined: Result<(Id, DiskJob), JoinError>) {
        match joined {
            Ok((job, DiskJob::Target { task, outcome })) => {
                self.pending_removals.finish(job);
                if self.reclaim.target_done(job, &outcome) {
                    self.reclaim_work_ended();
                }
                log_removal(&task, outcome);
            }
            Ok((
                _,
                DiskJob::LowSpace {
                    free_gb,
                    limit_gb,
                    largest,
                },
            )) => self.send_low_space_notice(free_gb, limit_gb, largest).await,
            Ok((job, DiskJob::Removal { removal, reason })) => {
                self.pending_removals.finish(job);
                if self.was_low_space && self.parts.settings.config.disk().reclaim {
                    // A team removed while the space is low counts for the notice of the crossing in the matter, so
                    // the human learns how much of the freed space a removal of a whole team was.
                    self.reclaim.teams = self.reclaim.teams.saturating_add(1);
                }
                super::removal::log_team_removed(&removal, &reason);
                self.removal_notice(&removal, &reason).await;
                if let Some(reply) = self.removal_waiters.remove(&job) {
                    super::deliver_answer(reply, Ok(agent_core::protocol::Reply::Removed { removal }));
                }
            }
            Err(error) => {
                self.pending_removals.finish(error.id());
                if let Some(reply) = self.removal_waiters.remove(&error.id()) {
                    super::deliver_answer(
                        reply,
                        Err(super::removal::internal(
                            "the removal job failed after the team left the state; files may remain",
                            &error,
                        )),
                    );
                }
                tracing::warn!(error = %error_chain(&error), "a disk job ended without an outcome");
            }
        }
    }

    /// Tells the human that free disk space is below `disk.low_free_gb`, with the largest worktrees or the reason they
    /// could not be listed.
    async fn send_low_space_notice(
        &mut self,
        free_gb: u64,
        limit_gb: u64,
        largest: Result<Vec<WorktreeUsage>, DirectorySizeError>,
    ) {
        let worktrees = match largest {
            Ok(list) if list.is_empty() => "none".to_owned(),
            Ok(list) => list
                .iter()
                .map(|usage| format!("- {}: {}", usage.path.display(), gibibytes_text(usage.bytes)))
                .collect::<Vec<_>>()
                .join("\n"),
            Err(error) => format!("cannot list the worktrees: {}", error_chain(&error)),
        };
        let values = match Variables::new()
            .with("free", free_gb.to_string())
            .and_then(|v| v.with("limit", limit_gb.to_string()))
            .and_then(|v| v.with("worktrees", worktrees))
        {
            Ok(values) => values,
            Err(error) => {
                tracing::warn!(error = %error_chain(&error), "cannot build the variables of the low disk notice");
                return;
            }
        };
        let rendered = match self.parts.texts.render(HarnessPrompt::NoticeLowDisk, &values) {
            Ok(rendered) => rendered,
            Err(error) => {
                tracing::warn!(error = %error_chain(&error), "cannot render the low disk notice");
                return;
            }
        };
        let mut split = rendered.splitn(2, '\n');
        let title = split.next().unwrap_or("Low free disk space").trim();
        let body = split.next().unwrap_or_default().trim();
        // The notice of the crossing is sent after its removals have ended, so it can say what was reclaimed; the one
        // the crossing's removals did not hold back belongs to a `reclaim = false` owner, which does no reclaiming.
        let body = if self.parts.settings.config.disk().reclaim {
            match self.reclaimed_line() {
                Some(line) => format!("{body}\n\n{line}"),
                None => body.to_owned(),
            }
        } else {
            body.to_owned()
        };
        self.deliver(title, &body, "low disk notice").await;
    }

    /// The `Reclaimed:` line of the low-space notice, rendered from the prompt catalog with the counts of the crossing:
    /// the freed bytes, the build directories and the teams. `None` when the line cannot be rendered: the log then says
    /// why, and the notice goes out without it.
    fn reclaimed_line(&self) -> Option<String> {
        let freed_gb = self.reclaim.freed_bytes / GIBIBYTE;
        let (build_dirs, teams) = (self.reclaim.build_dirs, self.reclaim.teams);
        // Nothing was freed at this crossing: the catalog carries its own text for that.
        if build_dirs == 0 && teams == 0 {
            return match self
                .parts
                .texts
                .render(HarnessPrompt::NoticeLowDiskReclaimedNone, &Variables::new())
            {
                Ok(line) => Some(body_of(&line)),
                Err(error) => {
                    tracing::warn!(error = %error_chain(&error), "cannot render the reclaimed line of the low-space notice");
                    None
                }
            };
        }
        let values = match Variables::new()
            .with("freed", freed_gb.to_string())
            .and_then(|values| values.with("build_dirs", build_dirs.to_string()))
            .and_then(|values| values.with("teams", teams.to_string()))
        {
            Ok(values) => values,
            Err(error) => {
                tracing::warn!(error = %error_chain(&error), "cannot build the reclaimed line's variables");
                return None;
            }
        };
        match self.parts.texts.render(HarnessPrompt::NoticeLowDiskReclaimed, &values) {
            Ok(line) => Some(body_of(&line)),
            Err(error) => {
                tracing::warn!(error = %error_chain(&error), "cannot render the reclaimed line of the low-space notice");
                None
            }
        }
    }

    /// Sends a notification, logging a failure: a notice that cannot be sent must not stop the owner.
    pub(super) async fn deliver(&mut self, title: &str, body: &str, what: &str) {
        if let Err(error) = self.try_deliver(title, body, what).await {
            // The cause was logged where it happened; the callers of `deliver` do not send the notice again.
            tracing::debug!(error = %error, "the {what} is not sent again");
        }
    }

    /// Sends a notification and says whether it can be sent again: the failure is logged, and a notice that no file
    /// of the notification directory holds is [`NotDelivered`]. A notice that cannot be built is dropped (the same
    /// text would fail again), and one whose file is written but whose command failed counts as delivered (sending it
    /// again would put a second file in the directory).
    pub(super) async fn try_deliver(&mut self, title: &str, body: &str, what: &str) -> Result<(), NotDelivered> {
        self.try_send(title, body, what, Call::Push).await
    }

    /// Writes a notification to its file without running the notification command: a record of a normal event that
    /// must not call the human. A failure is logged as by [`Owner::deliver`].
    pub(super) async fn deliver_filed_only(&mut self, title: &str, body: &str, what: &str) {
        if let Err(error) = self.try_send(title, body, what, Call::FileOnly).await {
            // The cause was logged where it happened; the record is not written again.
            tracing::debug!(error = %error, "the {what} is not written again");
        }
    }

    /// Sends or files a notification, as [`Owner::try_deliver`] says.
    async fn try_send(&mut self, title: &str, body: &str, what: &str, call: Call) -> Result<(), NotDelivered> {
        let notification = match Notification::new(title, body) {
            Ok(notification) => notification,
            Err(error) => {
                tracing::warn!(event = LogEvent::NotificationFailed.as_str(), error = %error_chain(&error), "cannot build the {what}");
                return Ok(());
            }
        };
        let now = match agent_core::state::Timestamp::now(&self.parts.clock) {
            Ok(now) => now,
            Err(error) => {
                tracing::warn!(event = LogEvent::NotificationFailed.as_str(), error = %error_chain(&error), "cannot time the {what}");
                return Err(NotDelivered);
            }
        };
        let sent = match call {
            Call::Push => self.parts.notifier.notify(now, &notification).await,
            Call::FileOnly => self.parts.notifier.notify_filed_only(now, &notification).await,
        };
        let Err(error) = sent else {
            return Ok(());
        };
        tracing::warn!(event = LogEvent::NotificationFailed.as_str(), error = %error_chain(&error), "cannot deliver the {what}");
        match error {
            NotifyError::Command { .. } | NotifyError::CommandFailed { .. } => Ok(()),
            NotifyError::CreateDir { .. }
            | NotifyError::Write { .. }
            | NotifyError::TooManyInOneSecond { .. }
            | NotifyError::Worker { .. }
            | NotifyError::EmergencyCommand { .. }
            | NotifyError::EmergencyFailed { .. } => Err(NotDelivered),
        }
    }
}

/// Whether a notification calls the human or is only written to its file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Call {
    /// The notification command is run: the human is called.
    Push,
    /// Only the file is written: a record of a normal event.
    FileOnly,
}

/// A notification that no file holds: it can be sent again. What went wrong is in the log.
#[derive(Debug, thiserror::Error)]
#[error("the notification was not delivered; the log says why")]
pub(super) struct NotDelivered;

/// The body of a catalog text whose first line is its title: every notification text of the catalog has a title line
/// and a body, and the low-space notice adds only the body of its reclaimed line to itself.
fn body_of(text: &str) -> String {
    text.split_once('\n')
        .map(|(_, body)| body.trim().to_owned())
        .unwrap_or_default()
}

/// Logs one removal of a build directory: released bytes at `info`, a kept directory at `warn`.
fn log_removal(task: &TaskId, outcome: BuildDirOutcome) {
    match outcome {
        BuildDirOutcome::Released { bytes } => {
            if bytes > 0 {
                tracing::info!(
                    event = LogEvent::BuildDirectoryRemoved.as_str(),
                    task = %task,
                    bytes = bytes,
                    "build directory removed"
                );
            }
        }
        BuildDirOutcome::Kept { reason } => {
            tracing::warn!(
                event = LogEvent::GitCallFailed.as_str(),
                task = %task,
                error = %reason,
                "cannot remove build directory"
            );
        }
    }
}

#[cfg(test)]
mod tests;
