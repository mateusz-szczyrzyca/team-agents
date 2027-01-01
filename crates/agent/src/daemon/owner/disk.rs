//! Free disk space of the home and the build directories released when it runs short. The measures and removals walk
//! the disk, so they run on the blocking pool; the owner's loop takes their outcomes from `disk_jobs` and acts on them.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use agent_core::config::default_build_dirs;
use agent_core::ids::TaskId;
use agent_core::kinds::Role;
use agent_core::log::LogEvent;
use agent_core::prompt::{HarnessPrompt, Variables, VariablesError};
use agent_core::protocol::Removal;
use agent_runtime::disk::{
    BuildDirError, DirectorySizeError, FreeSpace, GIBIBYTE, WorktreeUsage, gibibytes_text, largest_worktrees,
    remove_build_directories,
};
use agent_runtime::harness_prompts::RenderTextError;
use agent_runtime::notify::{Notification, NotifyError};
use agent_runtime::process::{CaptureError, error_chain};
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
    /// The task and existing build-directory count of each build-directory removal job that has not ended, by the
    /// job's id.
    target_jobs: HashMap<Id, (TaskId, u64)>,
}

impl PendingRemovals {
    /// Records that the build-directory removal job `job` of `task` has started.
    pub(super) fn start(&mut self, job: Id, task: &TaskId) {
        self.target_jobs.insert(job, (task.clone(), 0));
        self.start_all(job, std::slice::from_ref(task));
    }

    /// Records that the build-directory removal job `job` removes `directories` existing configured build directories.
    pub(super) fn record_directories(&mut self, job: Id, directories: u64) {
        if let Some((_, count)) = self.target_jobs.get_mut(&job) {
            *count = directories;
        }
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
        self.target_jobs.remove(&job);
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

    /// The build-directory removal job of `task` that has not ended and its existing configured directory count, if
    /// there is one.
    pub(super) fn target_job_of(&self, task: &TaskId) -> Option<(Id, u64)> {
        self.target_jobs
            .iter()
            .find(|(_, (owner, _))| owner == task)
            .map(|(job, (_, directories))| (*job, *directories))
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

/// What one crossing of the low-space limit freed, captured when its work ended so that its notice and log record
/// keep their own totals even after a later crossing begins.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ReclaimReport {
    /// Bytes freed by the crossing's ended removals.
    freed_bytes: u64,
    /// Build directories removed by the crossing's ended removals.
    build_dirs: u64,
    /// Teams removed at low disk space by the crossing's ended removals.
    teams: u64,
}

/// One low-space crossing whose work has not ended and been reported yet.
#[derive(Debug)]
struct Crossing {
    /// Free space measured when the crossing began, in whole gibibytes.
    free_gb: u64,
    /// The `disk.low_free_gb` limit when the crossing began, in whole gibibytes.
    limit_gb: u64,
    /// Bytes freed by this crossing's ended removals.
    freed_bytes: u64,
    /// Build directories removed by this crossing's ended removals.
    build_dirs: u64,
    /// Teams removed at low disk space by this crossing's ended removals.
    teams: u64,
    /// Jobs this crossing owns that have not ended yet.
    pending: HashSet<Id>,
    /// Whether this crossing waits for idle scans to end before it may be reported, because a finished team may still
    /// be removed at low disk space as work of this crossing, including teams a capped scan defers.
    awaiting_scan: bool,
}

impl Crossing {
    /// The totals of this crossing, as its log record and notice report them.
    fn report(&self) -> ReclaimReport {
        ReclaimReport {
            freed_bytes: self.freed_bytes,
            build_dirs: self.build_dirs,
            teams: self.teams,
        }
    }
}

/// What kind of removal a crossing owns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum JobKind {
    /// The removal of a reviewer's build directories.
    Target,
    /// The removal of a whole team at low disk space.
    Team,
}

/// How an idle scan ended, which decides whether the current crossing still expects work from a later scan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScanOutcome {
    /// The scan left no eligible low-disk team for a later scan.
    Completed,
    /// The scan's removal cap deferred at least one eligible low-disk team to a later scan.
    DeferredLowDiskTeams,
}

/// The crossing that owns one pending removal job and what its completion contributes to the crossing.
#[derive(Debug)]
struct OwnedJob {
    /// The crossing that owns the job.
    crossing: u64,
    /// How many configured build directories the job removes when it succeeds; zero for a team removal.
    directories: u64,
    /// Whether the job removes a reviewer's build directories or a whole team.
    kind: JobKind,
}

/// One crossing whose work has ended and whose report is ready to be logged and sent.
#[derive(Debug)]
struct ReclaimFinalized {
    /// Free space measured at the crossing, in whole gibibytes.
    free_gb: u64,
    /// The `disk.low_free_gb` limit at the crossing, in whole gibibytes.
    limit_gb: u64,
    /// What the crossing freed.
    report: ReclaimReport,
}

/// The reclaim work of the low-space crossings the owner has begun: each crossing keeps its own jobs and totals until
/// its work ends and its notice is sent, so overlapping crossings do not overwrite one another.
///
/// A crossing is a fall from at or above `disk.low_free_gb` to below it. Its work is the removal of the ended
/// reviewers' build directories and of the finished teams the idle scan removes at low disk space; it is over when
/// every job it owns has ended, whatever the outcome.
#[derive(Debug, Default)]
pub(super) struct Reclaim {
    /// The crossings whose work has not ended and been reported yet, by their id.
    crossings: BTreeMap<u64, Crossing>,
    /// The crossing of each pending job, by the job's id.
    jobs: HashMap<Id, OwnedJob>,
    /// The id the next crossing gets.
    next_id: u64,
    /// The crossing that low-disk team removals of the current idle scan belong to, while it has not been reported.
    current: Option<u64>,
    /// How many scheduling scopes hold crossing reports back, because they may still start work of a crossing (the
    /// idle scan, which starts the team removals after the crossing was measured).
    holds: u32,
}

impl Reclaim {
    /// A new crossing begins and returns its id; the caller registers the removals it starts.
    fn crossing_begins(&mut self, free_gb: u64, limit_gb: u64) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        self.crossings.insert(
            id,
            Crossing {
                free_gb,
                limit_gb,
                freed_bytes: 0,
                build_dirs: 0,
                teams: 0,
                pending: HashSet::new(),
                awaiting_scan: false,
            },
        );
        self.current = Some(id);
        id
    }

    /// Makes `crossing` wait for the next idle scan to end before it may be reported, because a finished team may
    /// still be removed at low disk space as work of this crossing.
    fn await_idle_scan(&mut self, crossing: u64) {
        if let Some(owned) = self.crossings.get_mut(&crossing) {
            owned.awaiting_scan = true;
        }
    }

    /// Registers the build-directory removal `job`, which removes `directories` existing configured directories, as
    /// work of `crossing`.
    fn target_started(&mut self, crossing: u64, job: Id, directories: u64) {
        let Some(owned) = self.crossings.get_mut(&crossing) else {
            return;
        };
        owned.pending.insert(job);
        self.jobs.insert(
            job,
            OwnedJob {
                crossing,
                directories,
                kind: JobKind::Target,
            },
        );
    }

    /// Whether `job` is already work of a crossing.
    fn owns(&self, job: Id) -> bool {
        self.jobs.contains_key(&job)
    }

    /// Registers the low-disk team removal `job` as work of the current crossing, when there is one.
    fn team_started(&mut self, job: Id) {
        let Some(crossing) = self.current else {
            return;
        };
        let Some(owned) = self.crossings.get_mut(&crossing) else {
            return;
        };
        owned.pending.insert(job);
        self.jobs.insert(
            job,
            OwnedJob {
                crossing,
                directories: 0,
                kind: JobKind::Team,
            },
        );
    }

    /// Holds crossing reports back until [`Reclaim::release_hold`], for a scope that may still start work of a
    /// crossing.
    fn hold(&mut self) {
        self.holds = self.holds.saturating_add(1);
    }

    /// Releases one hold and returns every crossing whose work has ended and can be reported now.
    fn release_hold(&mut self) -> Vec<ReclaimFinalized> {
        self.holds = self.holds.saturating_sub(1);
        self.take_ready()
    }

    /// Ends the idle scan: the current crossing keeps awaiting a later scan when the scan deferred eligible low-disk
    /// teams to it, and every other crossing stops awaiting. Releases the scan's hold on reports.
    fn scan_ended(&mut self, outcome: ScanOutcome) -> Vec<ReclaimFinalized> {
        let current = self.current;
        for (id, crossing) in &mut self.crossings {
            crossing.awaiting_scan = outcome == ScanOutcome::DeferredLowDiskTeams && Some(*id) == current;
        }
        self.release_hold()
    }

    /// Retires `job` from its crossing, applying `credit` to the crossing, and returns every crossing whose work has
    /// ended and can be reported now.
    fn retire(&mut self, job: Id, credit: impl FnOnce(&mut Crossing, &OwnedJob)) -> Vec<ReclaimFinalized> {
        if let Some(owned) = self.jobs.remove(&job)
            && let Some(crossing) = self.crossings.get_mut(&owned.crossing)
        {
            crossing.pending.remove(&job);
            credit(crossing, &owned);
        }
        self.take_ready()
    }

    /// Retires a build-directory removal job with its outcome: a released directory adds its bytes and configured
    /// directory count, a kept directory adds nothing.
    fn target_done(&mut self, job: Id, outcome: &BuildDirOutcome) -> Vec<ReclaimFinalized> {
        self.retire(job, |crossing, owned| {
            if owned.kind != JobKind::Target {
                return;
            }
            if let BuildDirOutcome::Released { bytes } = outcome {
                crossing.freed_bytes = crossing.freed_bytes.saturating_add(*bytes);
                crossing.build_dirs = crossing.build_dirs.saturating_add(owned.directories);
            }
        })
    }

    /// Retires a team removal job with the bytes it freed: a low-disk removal adds one removed team and its bytes.
    fn removal_done(&mut self, job: Id, freed_bytes: u64) -> Vec<ReclaimFinalized> {
        self.retire(job, |crossing, owned| {
            if owned.kind != JobKind::Team {
                return;
            }
            crossing.teams = crossing.teams.saturating_add(1);
            crossing.freed_bytes = crossing.freed_bytes.saturating_add(freed_bytes);
        })
    }

    /// Retires a job that ended without an outcome: it frees nothing, but the crossing's work goes on without it.
    fn job_failed(&mut self, job: Id) -> Vec<ReclaimFinalized> {
        self.retire(job, |_, _| {})
    }

    /// Returns every crossing whose work has ended and that no hold keeps back, removing them from the pending set.
    fn take_ready(&mut self) -> Vec<ReclaimFinalized> {
        if self.holds > 0 {
            return Vec::new();
        }
        let ready: Vec<u64> = self
            .crossings
            .iter()
            .filter(|(_, crossing)| crossing.pending.is_empty() && !crossing.awaiting_scan)
            .map(|(id, _)| *id)
            .collect();
        let mut finished = Vec::with_capacity(ready.len());
        for id in ready {
            let Some(crossing) = self.crossings.remove(&id) else {
                continue;
            };
            if self.current == Some(id) {
                self.current = None;
            }
            finished.push(ReclaimFinalized {
                free_gb: crossing.free_gb,
                limit_gb: crossing.limit_gb,
                report: crossing.report(),
            });
        }
        finished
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
        /// What the crossing of this notice reclaimed, or `None` when `disk.reclaim` is off.
        reclaim: Option<ReclaimReport>,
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

/// One ended reviewer whose worktree holds a build directory to release at a low-space crossing.
#[derive(Debug)]
struct ReviewerBuildDir {
    /// The reviewer task whose build directories are removed.
    task: TaskId,
    /// The worktree holding the build directories.
    worktree_dir: PathBuf,
    /// How many configured build directories exist in the worktree.
    directories: u64,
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
        let directories = build_dirs.iter().fold(0_u64, |count, build_dir| {
            if worktree_dir.join(build_dir.as_str()).is_dir() {
                count.saturating_add(1)
            } else {
                count
            }
        });
        let home = self.parts.store.home().clone();
        let dir: PathBuf = worktree_dir.to_path_buf();
        let owner_of = task.clone();
        let job = self.disk_jobs.spawn_blocking(move || DiskJob::Target {
            task: owner_of,
            outcome: BuildDirOutcome::from(remove_build_directories(&home, &dir, &build_dirs)),
        });
        self.pending_removals.start(job.id(), task);
        self.pending_removals.record_directories(job.id(), directories);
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
    fn start_low_space_notice(&mut self, free_gb: u64, limit_gb: u64, reclaim: Option<ReclaimReport>) {
        let home = self.parts.store.home().clone();
        self.disk_jobs.spawn_blocking(move || DiskJob::LowSpace {
            free_gb,
            limit_gb,
            largest: largest_worktrees(&home, 5),
            reclaim,
        });
    }

    /// Starts the reclaim work of a fresh low-space crossing: the removal of every ended reviewer's build directory
    /// while `disk.reclaim` is on, so that the notice of the crossing can say what was freed. With `disk.reclaim` off
    /// the crossing does what it has always done, and the notice goes out at once.
    fn start_reclaim_crossing(&mut self, free_gb: u64, limit_gb: u64) {
        if !self.parts.settings.config.disk().reclaim {
            self.start_low_space_notice(free_gb, limit_gb, None);
            return;
        }
        let crossing = self.reclaim.crossing_begins(free_gb, limit_gb);
        // A finished team is removed by the next idle scan at low disk space, and that removal is work of this
        // crossing, so the crossing waits for that scan before its notice and record go out.
        if self.parts.state.teams().iter().any(crate::daemon::team::is_finished) {
            self.reclaim.await_idle_scan(crossing);
        }
        for candidate in self.ended_reviewers_with_build_dirs() {
            if let Some((job, directories)) = self.pending_removals.target_job_of(&candidate.task) {
                if !self.reclaim.owns(job) {
                    self.reclaim.target_started(crossing, job, directories);
                }
                continue;
            }
            if self.pending_removals.contains(&candidate.task) {
                continue;
            }
            let job = self.remove_target(&candidate.task, &candidate.worktree_dir);
            self.reclaim.target_started(crossing, job, candidate.directories);
        }
        let ready = self.reclaim.take_ready();
        self.finish_reclaim_ready(ready);
    }

    /// Every reviewer task (`Role::Reviewer`, not an investigator or a security checker) whose no run is going and
    /// whose worktree holds a configured build directory, with the worktree and how many directories exist.
    fn ended_reviewers_with_build_dirs(&self) -> Vec<ReviewerBuildDir> {
        let home = self.parts.store.home();
        let mut candidates = Vec::new();
        for team in self.parts.state.teams() {
            let repo = team.repo();
            let build_dirs = self
                .parts
                .settings
                .config_for(repo)
                .repo(repo)
                .map_or_else(default_build_dirs, |repository| repository.build_dirs.clone());
            for member in team.reviewers() {
                if member.role().unwrap_or(Role::Reviewer) != Role::Reviewer {
                    continue;
                }
                let task = member.task();
                if self
                    .parts
                    .state
                    .find_task(task)
                    .is_some_and(|found| found.member.current_run().is_some())
                {
                    continue;
                }
                let worktree_dir = home.worktree_dir(repo, task);
                let directories = build_dirs.iter().fold(0_u64, |count, build_dir| {
                    if worktree_dir.join(build_dir.as_str()).is_dir() {
                        count.saturating_add(1)
                    } else {
                        count
                    }
                });
                if directories > 0 {
                    candidates.push(ReviewerBuildDir {
                        task: task.clone(),
                        worktree_dir,
                        directories,
                    });
                }
            }
        }
        candidates
    }

    /// Logs what one finished crossing freed.
    fn log_disk_reclaimed(report: &ReclaimReport) {
        tracing::info!(
            event = LogEvent::DiskReclaimed.as_str(),
            freed_bytes = report.freed_bytes,
            build_dirs = report.build_dirs,
            teams = report.teams,
            "the reclaim work of a low-space crossing has ended"
        );
    }

    /// Logs and sends the notice of every crossing whose work has ended.
    fn finish_reclaim_ready(&mut self, ready: Vec<ReclaimFinalized>) {
        for done in ready {
            Self::log_disk_reclaimed(&done.report);
            self.start_low_space_notice(done.free_gb, done.limit_gb, Some(done.report));
        }
    }

    /// Holds crossing reports back for the idle scan, which may still start low-disk team removals of the crossing.
    pub(super) fn reclaim_idle_scan_begin(&mut self) {
        self.reclaim.hold();
    }

    /// Releases the idle scan's hold and reports every crossing whose work has ended.
    pub(super) fn reclaim_idle_scan_end(&mut self) {
        let ready = self.reclaim.scan_ended(ScanOutcome::Completed);
        self.finish_reclaim_ready(ready);
    }

    /// Releases the idle scan's hold while keeping the current crossing open for the low-disk teams the scan
    /// deferred to a later scan.
    pub(super) fn reclaim_idle_scan_end_deferred(&mut self) {
        let ready = self.reclaim.scan_ended(ScanOutcome::DeferredLowDiskTeams);
        self.finish_reclaim_ready(ready);
    }

    /// Registers the low-disk team removal `job` as work of the current crossing, when there is one.
    pub(super) fn reclaim_team_job_started(&mut self, job: Id) {
        self.reclaim.team_started(job);
    }

    /// Acts on the outcome of a disk job the loop has taken: logs and announces a finished team removal, logs a build
    /// directory removal, sends the low-space notice.
    pub(super) async fn disk_job_done(&mut self, joined: Result<(Id, DiskJob), JoinError>) {
        match joined {
            Ok((job, DiskJob::Target { task, outcome })) => {
                self.pending_removals.finish(job);
                let ready = self.reclaim.target_done(job, &outcome);
                self.finish_reclaim_ready(ready);
                log_removal(&task, outcome);
            }
            Ok((
                _,
                DiskJob::LowSpace {
                    free_gb,
                    limit_gb,
                    largest,
                    reclaim,
                },
            )) => self.send_low_space_notice(free_gb, limit_gb, largest, reclaim).await,
            Ok((job, DiskJob::Removal { removal, reason })) => {
                self.pending_removals.finish(job);
                let freed_bytes = removal.freed_bytes;
                let ready = self.reclaim.removal_done(job, freed_bytes);
                self.finish_reclaim_ready(ready);
                super::removal::log_team_removed(&removal, &reason);
                self.removal_notice(&removal, &reason).await;
                if let Some(reply) = self.removal_waiters.remove(&job) {
                    super::deliver_answer(reply, Ok(agent_core::protocol::Reply::Removed { removal }));
                }
            }
            Err(error) => {
                let job = error.id();
                self.pending_removals.finish(job);
                let ready = self.reclaim.job_failed(job);
                self.finish_reclaim_ready(ready);
                if let Some(reply) = self.removal_waiters.remove(&job) {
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
    /// could not be listed. With a [`ReclaimReport`] the notice carries the crossing's `Reclaimed:` line.
    async fn send_low_space_notice(
        &mut self,
        free_gb: u64,
        limit_gb: u64,
        largest: Result<Vec<WorktreeUsage>, DirectorySizeError>,
        reclaim: Option<ReclaimReport>,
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
        let body = match reclaim {
            Some(report) => match self.reclaimed_line(&report) {
                Ok(line) => format!("{body}\n\n{line}"),
                Err(error) => {
                    tracing::warn!(error = %error_chain(&error), "cannot render the reclaimed line of the low-space notice");
                    body.to_owned()
                }
            },
            None => body.to_owned(),
        };
        self.deliver(title, &body, "low disk notice").await;
    }

    /// The `Reclaimed:` line of the low-space notice, rendered from the prompt catalog with the counts of `report`:
    /// the freed bytes, the build directories and the teams.
    ///
    /// # Errors
    /// [`ReclaimedLineError`] when the variables cannot be built, the catalog text cannot be rendered, or the rendered
    /// text has no title line.
    fn reclaimed_line(&self, report: &ReclaimReport) -> Result<String, ReclaimedLineError> {
        let freed_gb = report.freed_bytes.div_ceil(GIBIBYTE);
        let (build_dirs, teams) = (report.build_dirs, report.teams);
        // Nothing was freed at this crossing: the catalog carries its own text for that.
        if build_dirs == 0 && teams == 0 {
            let line = self
                .parts
                .texts
                .render(HarnessPrompt::NoticeLowDiskReclaimedNone, &Variables::new())
                .map_err(ReclaimedLineError::Render)?;
            return body_of(&line);
        }
        let values = Variables::new()
            .with("freed", freed_gb.to_string())
            .and_then(|values| values.with("build_dirs", build_dirs.to_string()))
            .and_then(|values| values.with("teams", teams.to_string()))
            .map_err(ReclaimedLineError::Variables)?;
        let line = self
            .parts
            .texts
            .render(HarnessPrompt::NoticeLowDiskReclaimed, &values)
            .map_err(ReclaimedLineError::Render)?;
        body_of(&line)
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
    /// again would put a second file in the directory). A command stopped at its time limit also counts as delivered.
    pub(super) async fn try_deliver(&mut self, title: &str, body: &str, what: &str) -> Result<(), NotDelivered> {
        // Both outcomes mean the file is written: the command's own result is in the log, not in the delivery.
        self.try_send(title, body, what, Call::Push).await.map(|_delivery| ())
    }

    /// Sends a notification like [`Owner::try_deliver`], with its command stopped at `limit`, and says how it ended. The
    /// command is never cancelled from outside: its process group is stopped and reaped by the capture.
    pub(super) async fn try_deliver_within(
        &mut self,
        title: &str,
        body: &str,
        what: &str,
        limit: Duration,
    ) -> Result<Delivery, NotDelivered> {
        self.try_send(title, body, what, Call::PushWithin(limit)).await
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
    async fn try_send(&mut self, title: &str, body: &str, what: &str, call: Call) -> Result<Delivery, NotDelivered> {
        let notification = match Notification::new(title, body) {
            Ok(notification) => notification,
            Err(error) => {
                tracing::warn!(event = LogEvent::NotificationFailed.as_str(), error = %error_chain(&error), "cannot build the {what}");
                return Ok(Delivery::Sent);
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
            Call::PushWithin(limit) => self.parts.notifier.notify_within(now, &notification, limit).await,
            Call::FileOnly => self.parts.notifier.notify_filed_only(now, &notification).await,
        };
        let Err(error) = sent else {
            return Ok(Delivery::Sent);
        };
        tracing::warn!(event = LogEvent::NotificationFailed.as_str(), error = %error_chain(&error), "cannot deliver the {what}");
        match error {
            NotifyError::Command {
                source: CaptureError::Timeout { .. },
                ..
            } => Ok(Delivery::TimedOut),
            NotifyError::Command { .. } | NotifyError::CommandFailed { .. } => Ok(Delivery::Sent),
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
    /// The notification command is run, with the configured time limit: the human is called.
    Push,
    /// The notification command is run under this time limit: the human is called.
    PushWithin(Duration),
    /// Only the file is written: a record of a normal event.
    FileOnly,
}

/// How a notice whose file is written ended. Both outcomes keep the file, so the notice is not written again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Delivery {
    /// The command ran to its end, or failed: the file stands as the delivery.
    Sent,
    /// The command was still running at its time limit and was stopped: the file stands as the delivery.
    TimedOut,
}

/// A notification that no file holds: it can be sent again. What went wrong is in the log.
#[derive(Debug, thiserror::Error)]
#[error("the notification was not delivered; the log says why")]
pub(super) struct NotDelivered;

/// Why the `Reclaimed:` line of the low-space notice could not be rendered.
#[derive(Debug, thiserror::Error)]
enum ReclaimedLineError {
    /// The variables of the line could not be built.
    #[error("cannot build the variables of the reclaimed line")]
    Variables(#[source] VariablesError),
    /// The prompt catalog could not render the line.
    #[error("cannot render the reclaimed line")]
    Render(#[source] RenderTextError),
    /// The rendered text has no title line separating its title from its body.
    #[error("the rendered reclaimed line has no title line")]
    NoTitleLine,
}

/// The body of a catalog text whose first line is its title: every notification text of the catalog has a title line
/// and a body, and the low-space notice adds only the body of its reclaimed line to itself.
fn body_of(text: &str) -> Result<String, ReclaimedLineError> {
    text.split_once('\n')
        .map(|(_, body)| body.trim().to_owned())
        .ok_or(ReclaimedLineError::NoTitleLine)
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
