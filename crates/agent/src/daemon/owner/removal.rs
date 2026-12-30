//! `agent remove <team>`: takes a team out of the daemon with what is only its own. The unmerged branches are bundled
//! first and the team's open pull requests are closed; only then does the team leave the state, and its worktrees, task
//! directories and local branches are deleted. The history, the notifications and the branches on GitHub stay. A team
//! with a run going is refused unless the request says `force`, which ends its runs first.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use agent_core::config::{AbsolutePath, EnvName, RepoName};
use agent_core::decide::control::DecidedBy;
use agent_core::ids::{AgentName, BranchName, TaskId, TeamId};
use agent_core::kinds::Role;
use agent_core::prompt::{HarnessPrompt, Variables};
use agent_core::protocol::{Client, Failure, FailureKind, Removal, RemoveRequest, Reply, Target};
use agent_core::state::{CommitId, ItemPhase, StopCause, Team, WakeDelivery};
use agent_runtime::agentbus::{DelegationStatus, DelegationUpdate};
use agent_runtime::disk::directory_size;
use agent_runtime::git::{CommitIdentity, DeleteMode, Git, GitError, RemoveMode, Revision, StatusEntry, TreeState};
use agent_runtime::github::{PullRequestUpdate, RepoSlug, StateChange};
use agent_runtime::history::Reader;
use agent_runtime::process::error_chain;
use agent_runtime::store::Home;
use tokio::sync::oneshot;
use tokio::task::Id;

use super::start::work_branch;
use super::{Owner, OwnerError, deliver_answer};
use crate::daemon::control::Steer;

/// What a removal decides before it changes anything: the directories to delete, the branches, the bundle, and the
/// bytes read for the directories before the team left the state when the removal was measured inline.
struct Plan {
    /// The agent whose identity git runs with; the removal makes no commit, so it only has to be one of the team's.
    agent: AgentName,
    /// The checkout of the repository, where git runs for what the worktrees share. It is not one of the worktrees
    /// that are removed, so it outlives them. `None` when no worktree of the repository is left.
    checkout: Option<AbsolutePath>,
    /// The team's tasks that have a worktree on disk, with the directory of each and the bytes read for it before the
    /// team left the state. `None` bytes mean the deletion job reads the directory right before it removes it.
    worktrees: Vec<(TaskId, AbsolutePath, Option<u64>)>,
    /// The task directories of the team that exist, with their tasks and their bytes as in `worktrees`.
    task_dirs: Vec<(TaskId, PathBuf, Option<u64>)>,
    /// The check build directories of the team's tasks (a marker may still be there without a directory), with their
    /// bytes as in `worktrees`.
    check_builds: Vec<(TaskId, PathBuf, Option<u64>)>,
    /// Every local branch the team works on or worked on.
    branches: BTreeSet<BranchName>,
    /// The branches that exist in the repository and so are deleted.
    existing: Vec<BranchName>,
    /// The existing branches with commits the base branch does not have: they go into the bundle.
    bundled: Vec<BranchName>,
    /// The worktrees with uncommitted tracked changes, whether cleanup later removes them or leaves them behind.
    dirty: Vec<AbsolutePath>,
    /// Worktree HEAD commits absent from the base, whether or not a team branch also holds them.
    /// Each is kept under `refs/agent-removed/<task>` in the bundle before the worktree is removed.
    heads: Vec<(TaskId, CommitId)>,
    /// What the plan found that the reply must name, such as a worktree that is not a git checkout.
    notes: Vec<String>,
}

/// How a removal learns the bytes of the directories it deletes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Measurement {
    /// Read every directory inline, before the team leaves the state: a directory that cannot be read refuses the
    /// removal and leaves the team and its files untouched, as the human command has always done.
    Before,
    /// Leave the bytes to the deletion job, which reads every directory right before it removes it.
    AtDeletion,
}

/// Why the pool workers' tasks of a team could not be read from the history.
#[derive(Debug, thiserror::Error)]
pub(super) enum ReadError {
    /// Opening or querying the history failed.
    #[error(transparent)]
    History(#[from] agent_runtime::history::ReadError),
    /// The blocking reader task failed to finish.
    #[error("the history reader task did not finish")]
    Join {
        /// What tokio said.
        source: tokio::task::JoinError,
    },
}

/// What a removal finds on disk before it reads anything: the worktrees and the task directories that exist, and
/// the check build directory of every task (a marker may be there without one).
struct RemovalDirs {
    /// The team's tasks that have a worktree on disk, with the directory of each.
    worktrees: Vec<(TaskId, AbsolutePath)>,
    /// The task directories of the team that exist, with their tasks.
    task_dirs: Vec<(TaskId, PathBuf)>,
    /// The check build directories of the team's tasks.
    check_builds: Vec<(TaskId, PathBuf)>,
    /// What locating the directories could not include, such as an unreadable history.
    notes: Vec<String>,
}

/// A removal whose state and bus are done inline: what to delete, the reply so far, and the checkout git runs in.
pub(super) struct RemovalState {
    /// The plan of what the removal takes away.
    plan: Plan,
    /// The reply built by the inline half, with the files still on disk.
    removal: Removal,
    /// Git for the plan's checkout with the team's identity; `None` when no worktree of the repository is left.
    git: Option<Git>,
}

/// Logs that a team was removed, with what the removal took away and left behind.
pub(super) fn log_team_removed(removal: &Removal, reason: &str) {
    tracing::info!(
        event = agent_core::log::LogEvent::TeamRemoved.as_str(),
        reason,
        bundle = %removal
            .bundle
            .as_ref()
            .map_or_else(|| "none".to_owned(), |path| path.as_path().display().to_string()),
        freed_bytes = removal.freed_bytes,
        team = %removal.team,
        tasks = removal.tasks.len(),
        bundled = removal.bundled.len(),
        left_behind = removal.left_behind.len(),
        "team removed"
    );
}

/// A failure of a removal step, with the cause in words for the human.
pub(super) fn internal(what: &str, error: &dyn std::error::Error) -> Failure {
    Failure {
        kind: FailureKind::Internal,
        message: format!("{what}: {}", error_chain(error)),
    }
}

/// The refusal for a team that is not in the state.
fn not_found(team: &TeamId) -> Failure {
    Failure {
        kind: FailureKind::NotFound,
        message: format!("there is no team {team}"),
    }
}

/// Whether a changed path of a worktree is one git does not track: `??` in the status.
fn is_untracked(entry: &StatusEntry) -> bool {
    entry.index == '?' && entry.worktree == '?'
}

/// The base branch of a removal: the cached `origin/<base>` when it exists locally, otherwise the local branch.
/// Removal never contacts the remote, so it keeps working offline.
async fn removal_base(git: &Git, base: &BranchName) -> Result<Revision, Failure> {
    match git.rev_parse(&Revision::RemoteBranch(base.clone())).await {
        Ok(_) => Ok(Revision::RemoteBranch(base.clone())),
        Err(GitError::UnknownRevision { .. }) => Ok(Revision::Branch(base.clone())),
        Err(error) => Err(internal("cannot read the cached base branch", &error)),
    }
}

/// Reads tracked changes and HEAD commits of Git worktrees, skipping plain directories.
/// HEAD commits not proven merged by ancestry or a same-team recorded merge are kept even when a team branch also holds them.
async fn inspect_worktrees(
    owner: &Owner,
    worktrees: &[(TaskId, AbsolutePath)],
    git: &Git,
    base: &Revision,
    team: &Team,
    agent: &AgentName,
) -> Result<(Vec<AbsolutePath>, Vec<(TaskId, CommitId)>), Failure> {
    let mut dirty = Vec::new();
    let mut heads = Vec::new();
    for (task, dir) in worktrees {
        if !exists(&dir.as_path().join(".git")).await? {
            continue;
        }
        let handle = owner.housekeeping_git(task, dir, agent).await?;
        match handle
            .tree_state()
            .await
            .map_err(|error| internal("cannot read a worktree", &error))?
        {
            TreeState::Dirty(entries) if entries.iter().any(|entry| !is_untracked(entry)) => {
                dirty.push(dir.clone());
            }
            // Untracked files alone are not changes of the work: git keeps no record of them.
            TreeState::Dirty(_) | TreeState::Clean => {}
        }
        let head = handle
            .rev_parse(&Revision::Head)
            .await
            .map_err(|error| internal("cannot read the HEAD of a worktree", &error))?;
        let merged = git
            .is_merged(&Revision::Commit(head.clone()), base, team)
            .await
            .map_err(|error| internal("cannot compare a HEAD with the base branch", &error))?;
        if !merged {
            heads.push((task.clone(), head));
        }
    }
    Ok((dirty, heads))
}

/// The reference under which the bundle keeps the HEAD commit of a worktree of `task`.
fn head_ref(task: &TaskId) -> String {
    format!("refs/agent-removed/{task}")
}

/// The bytes under `path`, walked on the blocking pool.
async fn size_of(path: PathBuf) -> Result<u64, Failure> {
    let measured = tokio::task::spawn_blocking(move || directory_size(&path))
        .await
        .map_err(|error| internal("the measure of a directory stopped", &error))?;
    measured.map_err(|error| internal("cannot measure a directory", &error))
}

/// Reads the bytes of every directory of a removal measured [`Measurement::Before`], refusing the removal when one of
/// them cannot be read; with [`Measurement::AtDeletion`] the bytes stay `None` and the deletion job reads each
/// directory right before it removes it. `path_of` reads the path out of the two kinds of directory in a plan.
async fn measure_dirs<P>(
    dirs: Vec<(TaskId, P)>,
    measurement: Measurement,
    path_of: impl Fn(&P) -> &Path,
) -> Result<Vec<(TaskId, P, Option<u64>)>, Failure> {
    let mut measured = Vec::with_capacity(dirs.len());
    for (task, dir) in dirs {
        let bytes = match measurement {
            Measurement::Before => Some(size_of(path_of(&dir).to_path_buf()).await?),
            Measurement::AtDeletion => None,
        };
        measured.push((task, dir, bytes));
    }
    Ok(measured)
}

/// Removes the tree under `path` on the blocking pool; the error is the file system's, or the failure to run the
/// removal at all.
async fn remove_tree(path: PathBuf) -> std::io::Result<()> {
    tokio::task::spawn_blocking(move || std::fs::remove_dir_all(&path))
        .await
        .map_err(std::io::Error::other)?
}

/// Removes a stopped task, making Go's read-only cache directories removable first.
async fn remove_task_tree(path: PathBuf) -> std::io::Result<()> {
    tokio::task::spawn_blocking(move || {
        use std::os::unix::fs::PermissionsExt;

        let mut pending = vec![path.join("cache")];
        while let Some(directory) = pending.pop() {
            let metadata = match std::fs::symlink_metadata(&directory) {
                Ok(metadata) => metadata,
                Err(source) if source.kind() == std::io::ErrorKind::NotFound => continue,
                Err(source) => return Err(source),
            };
            if !metadata.is_dir() {
                continue;
            }
            // Go module directories are read-only; make removable without following cache symlinks.
            let permissions = std::fs::Permissions::from_mode(metadata.permissions().mode() | 0o700);
            std::fs::set_permissions(&directory, permissions)?;
            for entry in std::fs::read_dir(&directory)? {
                let entry = entry?;
                if entry.file_type()?.is_dir() {
                    pending.push(entry.path());
                }
            }
        }
        std::fs::remove_dir_all(&path)
    })
    .await
    .map_err(std::io::Error::other)?
}

/// Whether `path` exists. Only "not found" is an answer; any other failure to look is a failure of the removal.
pub(super) async fn exists(path: &Path) -> Result<bool, Failure> {
    match tokio::fs::metadata(path).await {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(internal(&format!("cannot look at {}", path.display()), &error)),
    }
}

/// The path as an absolute path that git and the reply can name; a path that is not UTF-8 is refused, not replaced.
pub(super) fn absolute(path: &Path) -> Result<AbsolutePath, Failure> {
    let text = path.to_str().ok_or_else(|| Failure {
        kind: FailureKind::Internal,
        message: format!("the path {} is not UTF-8 and cannot be named", path.display()),
    })?;
    AbsolutePath::from_str(text).map_err(|error| internal(&format!("the path {text}"), &error))
}

/// Whether the protected identity record exists; inspection failures never select the legacy path.
///
/// # Errors
/// Returns [`Failure`] if the record key cannot be derived or its existence cannot be inspected.
pub(super) async fn has_record(home: &Home, worktree: &Path) -> Result<bool, Failure> {
    let record = agent_runtime::git::identity::record_path(home, worktree)
        .map_err(|error| internal("cannot locate protected worktree identity", &error))?;
    tokio::fs::try_exists(&record)
        .await
        .map_err(|error| internal(&format!("cannot inspect identity record {}", record.display()), &error))
}

/// The tasks of a team: its crew and its reviewers.
pub(super) fn tasks_of(team: &Team) -> Vec<TaskId> {
    team.crew()
        .roster()
        .into_iter()
        .map(|(_, member)| member.task().clone())
        .chain(team.reviewers().iter().map(|member| member.task().clone()))
        .collect()
}

/// Every local branch the team works on or worked on, as the state names them.
pub(super) fn branches_of(team: &Team) -> Result<BTreeSet<BranchName>, Failure> {
    let mut branches = BTreeSet::new();
    for (_, member) in team.crew().roster() {
        let branch = work_branch(team, member).map_err(|error| internal("cannot name a branch of the team", &error))?;
        branches.insert(branch);
    }
    for progress in team.items() {
        match progress.phase() {
            ItemPhase::InProgress { branch, .. } => {
                branches.insert(branch.clone());
            }
            ItemPhase::Fixing { branch, pr, .. } => {
                branches.insert(branch.clone());
                branches.insert(pr.branch.clone());
            }
            ItemPhase::InReview { pr, .. } | ItemPhase::Approved { pr, .. } => {
                branches.insert(pr.branch.clone());
            }
            ItemPhase::Pending | ItemPhase::Done { .. } => {}
        }
    }
    Ok(branches)
}

/// The checkout that git runs in for a worktree of a repository: the directory above the common git directory, which
/// the removal of a worktree does not touch; for a bare repository, the common directory itself.
pub(super) async fn checkout_of(git: &Git) -> Result<AbsolutePath, Failure> {
    let common = git
        .common_dir()
        .await
        .map_err(|error| internal("cannot find the repository of a worktree", &error))?;
    let checkout = match common.parent() {
        Some(parent) if common.file_name() == Some(OsStr::new(".git")) => parent.to_path_buf(),
        _ => common,
    };
    absolute(&checkout)
}

impl Owner {
    /// Starts a requested removal and keeps its reply until the deletion job has ended.
    ///
    /// # Errors
    /// [`OwnerError`] when the state cannot be saved.
    pub(super) async fn remove_deferred(
        &mut self,
        client: &Client,
        request: RemoveRequest,
        decided_by: DecidedBy,
        reply: oneshot::Sender<Result<Reply, Failure>>,
    ) -> Result<(), OwnerError> {
        match self.start_requested_removal(client, request, decided_by).await? {
            Ok(job) => {
                self.removal_waiters.insert(job, reply);
            }
            Err(failure) => deliver_answer(reply, Err(failure)),
        }
        Ok(())
    }

    /// Waits for the removal job in tests that drive the owner without its event loop.
    ///
    /// # Errors
    /// [`OwnerError`] when the state cannot be saved.
    #[cfg(test)]
    pub(super) async fn remove_reply(
        &mut self,
        client: &Client,
        request: RemoveRequest,
        decided_by: DecidedBy,
    ) -> Result<Result<Reply, Failure>, OwnerError> {
        let job = match self.start_requested_removal(client, request, decided_by).await? {
            Ok(job) => job,
            Err(failure) => return Ok(Err(failure)),
        };
        let (reply, mut answer) = oneshot::channel();
        self.removal_waiters.insert(job, reply);
        while self.removal_waiters.contains_key(&job) {
            let Some(joined) = self.disk_jobs.join_next_with_id().await else {
                break;
            };
            self.disk_job_done(joined).await;
        }
        match answer.try_recv() {
            Ok(answer) => Ok(answer),
            Err(error) => Ok(Err(internal("the removal job ended without an answer", &error))),
        }
    }

    /// Removes the team `request.team` as the human did.
    ///
    /// # Errors
    /// [`OwnerError`] when the state cannot be saved.
    #[cfg(test)]
    pub(super) async fn remove_request(
        &mut self,
        client: &Client,
        request: RemoveRequest,
    ) -> Result<Result<Removal, Failure>, OwnerError> {
        Ok(self
            .remove_reply(client, request, DecidedBy::Human)
            .await?
            .and_then(|reply| {
                if let Reply::Removed { removal } = reply {
                    Ok(*removal)
                } else {
                    Err(Failure {
                        kind: FailureKind::Internal,
                        message: "the removal job returned an unexpected answer".to_owned(),
                    })
                }
            }))
    }

    /// Performs the safeguards and size measurement for a requested removal, then starts its deletion job.
    ///
    /// # Errors
    /// [`OwnerError`] when the state cannot be saved.
    async fn start_requested_removal(
        &mut self,
        client: &Client,
        request: RemoveRequest,
        decided_by: DecidedBy,
    ) -> Result<Result<Id, Failure>, OwnerError> {
        let reason = match &decided_by {
            DecidedBy::Human => "requested by the human".to_owned(),
            DecidedBy::Supervisor { name } => format!("requested by supervisor {name}"),
            DecidedBy::Run { task } => format!("requested by the run of task {task}"),
        };
        let state = match self
            .removal_inline(client, &request, Measurement::Before, decided_by)
            .await?
        {
            Ok(state) => state,
            Err(failure) => return Ok(Err(failure)),
        };
        Ok(Ok(self.start_removal_job(state, reason)))
    }

    /// The steps of a removal that the human command and an idle team run inline: the safeguards, the plan (with the
    /// directory bytes only for [`Measurement::Before`]), the bundle, the pull requests, the state and the bus. The
    /// caller then deletes the files in a background job.
    ///
    /// # Errors
    /// [`OwnerError`] when the state cannot be saved; the inner [`Failure`] refuses the removal and leaves everything
    /// as it was.
    pub(super) async fn removal_inline(
        &mut self,
        client: &Client,
        request: &RemoveRequest,
        measurement: Measurement,
        decided_by: DecidedBy,
    ) -> Result<Result<RemovalState, Failure>, OwnerError> {
        let Some(team) = self.parts.state.team(&request.team) else {
            return Ok(Err(not_found(&request.team)));
        };
        let tasks = tasks_of(team);
        let pool_workers = self.active_pool_workers_of(&request.team, &tasks);
        while let Some(joined) = self.gate_answers.try_join_next_with_id() {
            self.gate_answer_done(joined)?;
        }
        let running: Vec<TaskId> = tasks
            .iter()
            .chain(&pool_workers)
            .filter(|task| {
                self.in_flight.contains(*task)
                    || self.parked.contains_key(*task)
                    || self.request_checking.values().any(|checking| checking.task() == *task)
                    || self
                        .shift_tracking
                        .gate_answer_tasks
                        .values()
                        .any(|owner| owner == *task)
            })
            .cloned()
            .collect();
        let stopped = match self
            .settle_removal(client, request, &tasks, &pool_workers, running, decided_by)
            .await?
        {
            Ok(stopped) => stopped,
            Err(failure) => return Ok(Err(failure)),
        };
        while tasks
            .iter()
            .chain(&pool_workers)
            .any(|task| self.pending_removals.contains(task))
        {
            if let Some(joined) = self.disk_jobs.join_next_with_id().await {
                self.disk_job_done(joined).await;
            }
        }
        let plan = match self.removal_plan(&request.team, measurement).await {
            Ok(plan) => plan,
            Err(failure) => return Ok(Err(failure)),
        };
        let mut removal = Removal {
            team: request.team.clone(),
            stopped,
            tasks: tasks.clone(),
            bundle: None,
            bundled: plan.bundled.clone(),
            branches: Vec::new(),
            closed_pull_requests: Vec::new(),
            dirty_worktrees: plan.dirty.clone(),
            freed_bytes: 0,
            left_behind: plan.notes.clone(),
        };
        if let Err(failure) = self.write_bundle(&request.team, &plan, &mut removal).await {
            return Ok(Err(failure));
        }
        if let Err(failure) = self.close_team_pulls(&request.team, &plan, &mut removal).await {
            return Ok(Err(failure));
        }
        for task in &tasks {
            if let Some(delivery) = self.parts.state.wake_delivery(task) {
                let (phase, message, count) = match delivery {
                    WakeDelivery::Pending { message, count } => ("pending", message, count),
                    WakeDelivery::Delivered { message, count } => ("delivered", message, count),
                };
                let message = message.map_or_else(|| "unknown".to_owned(), |message| message.to_string());
                removal.left_behind.push(format!(
                    "removed wake budget: task {task}, message {message}, count {count}, state {phase}, source {}",
                    self.parts.store.home().state_file().display()
                ));
            }
        }
        // The team leaves the state before anything on disk goes: a daemon that stops in between has a team that is
        // gone and files left behind, never files gone under a team that the state still lists.
        let mut next = self.parts.state.clone();
        if next.remove_team(&request.team).is_none() {
            return Ok(Err(not_found(&request.team)));
        }
        self.parts.store.save(&next).await?;
        self.parts.state = next;
        self.forget_team(&request.team, &tasks);
        self.release_on_bus(&request.team, &tasks, &mut removal).await;
        let git = plan
            .checkout
            .as_ref()
            .map(|checkout| self.git_at(checkout, &plan.agent));
        Ok(Ok(RemovalState { plan, removal, git }))
    }

    /// Starts the background job that deletes the files of a removal whose inline half is done, reading each directory
    /// it was not measured for right before it removes it. The tasks count as pending until the job ends, so no run
    /// starts on a directory that is being deleted. Returns the job identity for clients waiting for its outcome.
    pub(super) fn start_removal_job(&mut self, state: RemovalState, reason: String) -> Id {
        let RemovalState { plan, removal, git } = state;
        let home = self.parts.store.home().clone();
        let tasks = removal.tasks.clone();
        let job = self.disk_jobs.spawn(async move {
            super::disk::DiskJob::Removal {
                removal: Box::new(delete_local(home, git, plan, removal).await),
                reason,
            }
        });
        self.pending_removals.start_all(job.id(), &tasks);
        job.id()
    }

    /// Active pool worker tasks currently running, serving a request, or running a result check for `team`, excluding
    /// `roster_tasks`, in deterministic order.
    fn active_pool_workers_of(&self, team: &TeamId, roster_tasks: &[TaskId]) -> Vec<TaskId> {
        let mut found = BTreeSet::new();
        for (task, run_team) in &self.pool_dispatch.run_teams {
            if run_team == team && !roster_tasks.contains(task) {
                found.insert(task.clone());
            }
        }
        for (task, served) in &self.serving {
            if roster_tasks.contains(&served.requester_task) && !roster_tasks.contains(task) {
                found.insert(task.clone());
            }
        }
        for checking in self.request_checking.values() {
            if checking.team() == team && !roster_tasks.contains(checking.task()) {
                found.insert(checking.task().clone());
            }
        }
        found.into_iter().collect()
    }

    /// Refuses active work unless forced, then ends and joins it before removal can touch its files.
    async fn settle_removal(
        &mut self,
        client: &Client,
        request: &RemoveRequest,
        tasks: &[TaskId],
        pool_workers: &[TaskId],
        running: Vec<TaskId>,
        decided_by: DecidedBy,
    ) -> Result<Result<Vec<TaskId>, Failure>, OwnerError> {
        if !running.is_empty() {
            if !request.force {
                let names: Vec<String> = running.iter().map(ToString::to_string).collect();
                return Ok(Err(Failure {
                    kind: FailureKind::Conflict,
                    message: format!(
                        "team {} has a run going in {}: stop it with `agent stop`, or remove it with --force, which \
                         ends its runs first",
                        request.team,
                        names.join(", ")
                    ),
                }));
            }
            for task in tasks.iter().chain(pool_workers) {
                self.stop_gates(task);
            }
            if tasks
                .iter()
                .any(|task| self.in_flight.contains(task) || self.parked.contains_key(task))
                && let Err(failure) = self
                    .control_request(client, Steer::Stop, &Target::Team(request.team.clone()), decided_by)
                    .await?
            {
                return Ok(Err(failure));
            }
            let mut halted_workers = Vec::new();
            for task in pool_workers {
                if self.in_flight.contains(task) || self.parked.contains_key(task) {
                    self.stop_causes.insert(task.clone(), StopCause::Human);
                    self.request_stops.insert(task.clone());
                    if let Some(cancel) = self.cancels.get(task) {
                        cancel.cancel();
                    }
                    halted_workers.push(task.clone());
                }
            }
            if !halted_workers.is_empty() {
                self.settle_halted(&halted_workers).await?;
            }
            while self
                .shift_tracking
                .gate_answer_tasks
                .values()
                .any(|task| tasks.contains(task) || pool_workers.contains(task))
            {
                if let Some(joined) = self.gate_answers.join_next_with_id().await {
                    self.gate_answer_done(joined)?;
                }
            }
            while self
                .request_checking
                .values()
                .any(|checking| tasks.contains(checking.task()) || pool_workers.contains(checking.task()))
            {
                if let Some(joined) = self.request_checks.join_next_with_id().await {
                    self.request_check_done(joined).await?;
                }
            }
            if tasks
                .iter()
                .chain(pool_workers)
                .any(|task| self.in_flight.contains(task))
            {
                return Ok(Err(Failure {
                    kind: FailureKind::Conflict,
                    message: format!(
                        "a run of team {} did not end after it was stopped: try again",
                        request.team
                    ),
                }));
            }
        }
        let checks: Vec<_> = self.aborted_checks.iter().copied().collect();
        while checks.iter().any(|id| self.aborted_checks.contains(id)) {
            if let Some(joined) = self.checks.join_next_with_id().await {
                self.check_batch_done(joined).await?;
            }
        }
        Ok(Ok(running))
    }

    /// Reports a completed removal; notification failure cannot undo deleted files and is logged.
    pub(super) async fn removal_notice(&mut self, removal: &Removal, reason: &str) {
        let rendered = (|| -> Result<String, Failure> {
            let bundle = removal.bundle.as_ref().map_or_else(
                || "none (all work is merged into the base branch)".to_owned(),
                |path| path.as_path().display().to_string(),
            );
            let values = Variables::new()
                .with("team", removal.team.to_string())
                .and_then(|v| v.with("reason", reason))
                .and_then(|v| v.with("bundle", bundle))
                .and_then(|v| v.with("bytes", removal.freed_bytes.to_string()))
                .map_err(|error| internal("cannot build removal notice variables", &error))?;
            self.parts
                .texts
                .render(HarnessPrompt::NoticeTeamRemoved, &values)
                .map_err(|error| internal("cannot render removal notice", &error))
        })();
        match rendered {
            Ok(text) => {
                let (title, body) = text.split_once('\n').unwrap_or((text.as_str(), ""));
                self.deliver(title, body, "team removal notice").await;
            }
            Err(error) => tracing::warn!(
                event = agent_core::log::LogEvent::NotificationFailed.as_str(),
                team = %removal.team,
                error = %error.message,
                "cannot render the team removal notice"
            ),
        }
    }

    /// Decides the removal of `team_id`; nothing is changed. With [`Measurement::Before`] every directory is read here
    /// and the removal is refused when one cannot be read; with [`Measurement::AtDeletion`] the deletion job reads
    /// each directory right before it removes it.
    async fn removal_plan(&self, team_id: &TeamId, measurement: Measurement) -> Result<Plan, Failure> {
        let Some(team) = self.parts.state.team(team_id) else {
            return Err(not_found(team_id));
        };
        let repo = team.repo().clone();
        let base = self
            .parts
            .settings
            .config
            .repo(&repo)
            .map(|config| config.base_branch.clone())
            .ok_or_else(|| Failure {
                kind: FailureKind::NotFound,
                message: format!("repository {repo} of team {team_id} is not in the configuration"),
            })?;
        let (_, first) = team.crew().roster().into_iter().next().ok_or_else(|| Failure {
            kind: FailureKind::Internal,
            message: format!("team {team_id} has no crew to take its identity from"),
        })?;
        let agent = AgentName::from_str(first.agent().name()).map_err(|error| internal("an agent name", &error))?;
        let RemovalDirs {
            worktrees,
            task_dirs,
            check_builds,
            mut notes,
        } = self.locate_removal(team, &repo).await?;
        let mut branches = branches_of(team)?;
        // With none of its own worktrees left (the cleanup after a merge takes them), the team's branches are still
        // reached through any other worktree of the same repository: every worktree shares the repository's branches.
        let (checkout, checkout_notes) = if worktrees.is_empty() {
            (self.repository_checkout(&repo, &agent).await?, Vec::new())
        } else {
            self.removal_checkout(&worktrees, &agent).await?
        };
        notes.extend(checkout_notes);
        if checkout.is_none() && worktrees.is_empty() {
            let names: Vec<&str> = branches.iter().map(BranchName::as_str).collect();
            return Err(Failure {
                kind: FailureKind::Refused,
                message: format!(
                    "cannot remove team {team_id}: no worktree survives to reach its local branches ({}); \
                     keep one worktree, or bundle and delete the branches by hand; nothing was deleted",
                    names.join(", ")
                ),
            });
        }
        let mut existing = Vec::new();
        let mut bundled = Vec::new();
        let mut dirty = Vec::new();
        let mut heads = Vec::new();
        if let Some(checkout) = &checkout {
            let git = self.git_at(checkout, &agent);
            let base = removal_base(&git, &base).await?;
            // A branch of the team is one whose name carries one of its task IDs, also a branch the state no longer names
            // (a split part's, say): it is bundled and deleted like the others.
            let listed = git
                .local_branches()
                .await
                .map_err(|error| internal("cannot list the branches", &error))?;
            for branch in listed {
                if tasks_of(team)
                    .iter()
                    .any(|task| branch.as_str().contains(task.as_str()))
                {
                    branches.insert(branch);
                }
            }
            for branch in &branches {
                let Some(tip) = git
                    .branch_tip(branch)
                    .await
                    .map_err(|error| internal("cannot read a branch", &error))?
                else {
                    continue;
                };
                existing.push(branch.clone());
                let merged = git
                    .is_merged(&Revision::Commit(tip), &base, team)
                    .await
                    .map_err(|error| internal("cannot compare a branch with the base branch", &error))?;
                if !merged {
                    bundled.push(branch.clone());
                }
            }
            let (inspected_dirty, inspected_heads) =
                inspect_worktrees(self, &worktrees, &git, &base, team, &agent).await?;
            dirty = inspected_dirty;
            heads = inspected_heads;
        }
        Ok(Plan {
            agent,
            checkout,
            worktrees: measure_dirs(worktrees, measurement, AbsolutePath::as_path).await?,
            task_dirs: measure_dirs(task_dirs, measurement, PathBuf::as_path).await?,
            check_builds: measure_dirs(check_builds, measurement, PathBuf::as_path).await?,
            branches,
            existing,
            bundled,
            dirty,
            heads,
            notes,
        })
    }

    /// Reads the trusted checkout retained for worktrees created before identity records existed.
    async fn saved_checkout(&self, worktree: &Path) -> Result<AbsolutePath, Failure> {
        let home = self.parts.store.home();
        let (repo, _) = home.worktree_of(worktree).ok_or_else(|| Failure {
            kind: FailureKind::Internal,
            message: format!("cannot identify the repository of {}", worktree.display()),
        })?;
        let file = home.snapshot_checkout_file(&repo);
        let text = tokio::fs::read_to_string(&file)
            .await
            .map_err(|error| internal(&format!("cannot read saved checkout {}", file.display()), &error))?;
        AbsolutePath::from_str(text.trim_end_matches('\n'))
            .map_err(|error| internal(&format!("invalid saved checkout in {}", file.display()), &error))
    }

    /// Recorded trees retain their task boundary; legacy trees are read from the trusted checkout's admin directory.
    ///
    /// # Errors
    /// Returns [`Failure`] if the saved checkout cannot be read or its repository metadata cannot be located.
    pub(super) async fn housekeeping_git(
        &self,
        task: &TaskId,
        worktree: &AbsolutePath,
        agent: &AgentName,
    ) -> Result<Git, Failure> {
        if has_record(self.parts.store.home(), worktree.as_path()).await? {
            return Ok(self.task_git_for(task, worktree, agent));
        }
        let checkout = self.saved_checkout(worktree.as_path()).await?;
        let mut git = self.git_at(&checkout, agent);
        let common = git
            .common_dir()
            .await
            .map_err(|error| internal("cannot find the repository of the saved checkout", &error))?;
        let admin = absolute(&common.join("worktrees").join(task.as_str()))?;
        let config = admin.as_path().join("config.worktree");
        match tokio::fs::symlink_metadata(&config).await {
            Ok(_) => {
                return Err(Failure {
                    kind: FailureKind::Internal,
                    message: format!("legacy worktree configuration is not trusted: {}", config.display()),
                });
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(internal(&format!("cannot inspect {}", config.display()), &error)),
        }
        let common = absolute(&common)?;
        // Explicit metadata paths avoid discovering anything through the legacy worktree's mutable .git file.
        for (name, value) in [
            ("GIT_DIR", &admin),
            ("GIT_COMMON_DIR", &common),
            ("GIT_WORK_TREE", worktree),
        ] {
            let name = EnvName::from_str(name).map_err(|error| internal("invalid Git environment name", &error))?;
            let text = value.as_path().to_str().ok_or_else(|| Failure {
                kind: FailureKind::Internal,
                message: format!("the Git path {} is not UTF-8", value.as_path().display()),
            })?;
            git = git.with_env(name, text);
        }
        // Match the recorded path's configuration pins even when the trusted common config enables helpers.
        for (name, value) in [
            ("GIT_CONFIG_COUNT", "2"),
            ("GIT_CONFIG_KEY_0", "core.fsmonitor"),
            ("GIT_CONFIG_VALUE_0", "false"),
            ("GIT_CONFIG_KEY_1", "diff.external"),
            ("GIT_CONFIG_VALUE_1", ""),
        ] {
            let name = EnvName::from_str(name).map_err(|error| internal("invalid Git environment name", &error))?;
            git = git.with_env(name, value);
        }
        Ok(git)
    }

    /// Finds a repository through a surviving worktree, refusing damaged Git metadata.
    async fn removal_checkout(
        &self,
        worktrees: &[(TaskId, AbsolutePath)],
        agent: &AgentName,
    ) -> Result<(Option<AbsolutePath>, Vec<String>), Failure> {
        // Recorded trees use their Git boundary; legacy trees require readable saved checkout metadata.
        // Plain directories hold no commits and are named in the reply; damaged checkout metadata refuses removal.
        let mut checkout = None;
        let mut notes = Vec::new();
        for (task, dir) in worktrees {
            if !has_record(self.parts.store.home(), dir.as_path()).await? {
                if exists(&dir.as_path().join(".git")).await? {
                    checkout = Some(self.saved_checkout(dir.as_path()).await?);
                    break;
                }
                notes.push(format!("worktree of {task} is not a git checkout"));
                continue;
            }
            match checkout_of(&self.task_git_for(task, dir, agent)).await {
                Ok(found) => {
                    checkout = Some(found);
                    break;
                }
                Err(failure) => {
                    // A broken Git directory may still own unbundled commits: refuse before deleting anything.
                    if exists(&dir.as_path().join(".git")).await? {
                        return Err(failure);
                    }
                    notes.push(format!("worktree of {task} is not a git checkout: {}", failure.message));
                }
            }
        }
        Ok((checkout, notes))
    }

    /// Finds `repo` through surviving worktrees in name order, then through the checkout saved in
    /// `snapshot-checkouts/<repo>`, or returns `None` when neither provides a checkout.
    /// Recorded trees whose Git boundary cannot be read are skipped. Legacy trees require readable, absolute saved
    /// checkout metadata; a missing or invalid file or an identity-record inspection error refuses removal.
    async fn repository_checkout(&self, repo: &RepoName, agent: &AgentName) -> Result<Option<AbsolutePath>, Failure> {
        let dir = self.parts.store.home().worktrees_dir().join(repo.as_str());
        let mut entries = match tokio::fs::read_dir(&dir).await {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return self.recorded_checkout(repo).await,
            Err(error) => return Err(internal("cannot list the worktrees of the repository", &error)),
        };
        let mut dirs = Vec::new();
        while let Some(entry) = entries
            .next_entry()
            .await
            .map_err(|error| internal("cannot list the worktrees of the repository", &error))?
        {
            dirs.push(entry.path());
        }
        dirs.sort();
        for dir in dirs {
            if !exists(&dir.join(".git")).await? {
                continue;
            }
            let Some((_, task)) = self.parts.store.home().worktree_of(&dir) else {
                continue;
            };
            if !has_record(self.parts.store.home(), &dir).await? {
                return self.saved_checkout(&dir).await.map(Some);
            }
            let git = self.task_git_for(&task, &absolute(&dir)?, agent);
            if let Ok(found) = checkout_of(&git).await {
                return Ok(Some(found));
            }
        }
        self.recorded_checkout(repo).await
    }

    /// The checkout of `repo` that `snapshot-checkouts/<repo>` names, when no worktree of the repository is left (its
    /// last team finished); `None` when the file is missing or names no git checkout.
    async fn recorded_checkout(&self, repo: &RepoName) -> Result<Option<AbsolutePath>, Failure> {
        let file = self.parts.store.home().snapshot_checkout_file(repo);
        let text = match tokio::fs::read_to_string(&file).await {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(internal(
                    &format!("cannot read saved checkout {}", file.display()),
                    &error,
                ));
            }
        };
        let checkout = AbsolutePath::from_str(text.trim_end_matches('\n'))
            .map_err(|error| internal(&format!("invalid saved checkout in {}", file.display()), &error))?;
        if exists(&checkout.as_path().join(".git")).await? {
            Ok(Some(checkout))
        } else {
            Ok(None)
        }
    }

    /// The distinct tasks of the pool workers that ran for `team`, as the history records them.
    ///
    /// # Errors
    /// [`ReadError`] when the history cannot be opened or queried, or the blocking reader task fails.
    pub(super) async fn worker_tasks_of(&self, team: &TeamId) -> Result<Vec<TaskId>, ReadError> {
        let path = self.parts.store.home().history_file();
        let team = team.clone();
        tokio::task::spawn_blocking(move || {
            let reader = Reader::open(&path)?;
            let runs = reader.runs_of_team(&team)?;
            let mut seen = BTreeSet::new();
            let mut tasks = Vec::new();
            for row in runs {
                if row.start.value.role == Role::Worker && seen.insert(row.start.value.task.clone()) {
                    tasks.push(row.start.value.task);
                }
            }
            Ok(tasks)
        })
        .await
        .map_err(|source| ReadError::Join { source })?
    }

    /// The worktrees of `team` that exist and its task directories that exist, and the check build directory of every
    /// task. No size is walked here: the plan reads the bytes later, inline for the human command and in the deletion
    /// job for an idle team.
    async fn locate_removal(&self, team: &Team, repo: &RepoName) -> Result<RemovalDirs, Failure> {
        let home = self.parts.store.home();
        let mut worktrees = Vec::new();
        let mut task_dirs = Vec::new();
        let mut check_builds = Vec::new();
        let mut notes = Vec::new();
        let members = tasks_of(team);
        let member_set: BTreeSet<TaskId> = members.iter().cloned().collect();
        for task in members {
            let dir = home.worktree_dir(repo, &task);
            if exists(&dir).await? {
                worktrees.push((task.clone(), absolute(&dir)?));
            }
            for dir in [home.task_dir(&task), home.records_dir(&task)] {
                if exists(&dir).await? {
                    task_dirs.push((task.clone(), dir));
                }
            }
            // Every task is listed, not only one with a build: a task that ended before a check built anything keeps
            // only its ended marker, and the removal takes that away with the directory (`remove_retained`).
            check_builds.push((task.clone(), home.check_build_dir(&task)));
        }
        match self.worker_tasks_of(team.id()).await {
            Ok(worker_tasks) => {
                for task in worker_tasks {
                    if member_set.contains(&task) {
                        continue;
                    }
                    for dir in [home.task_dir(&task), home.records_dir(&task)] {
                        if exists(&dir).await? {
                            task_dirs.push((task.clone(), dir));
                        }
                    }
                    check_builds.push((task.clone(), home.check_build_dir(&task)));
                }
            }
            Err(error) => {
                notes.push(format!(
                    "the task directories of the team's workers are kept: the history cannot be read: {}",
                    error_chain(&error)
                ));
            }
        }
        Ok(RemovalDirs {
            worktrees,
            task_dirs,
            check_builds,
            notes,
        })
    }

    /// Git for `dir`, with the identity of `agent`.
    pub(super) fn git_at(&self, dir: &AbsolutePath, agent: &AgentName) -> Git {
        self.task_git.checkout(
            dir.clone(),
            CommitIdentity::for_agent(self.parts.settings.config.git(), agent),
        )
    }

    /// Writes the unmerged branches of the team into its bundle; nothing is written when every branch is in the base.
    ///
    /// # Errors
    /// [`Failure`] when the bundle cannot be written; the state and the files are then unchanged.
    async fn write_bundle(&self, team: &TeamId, plan: &Plan, removal: &mut Removal) -> Result<(), Failure> {
        if plan.bundled.is_empty() && plan.heads.is_empty() {
            return Ok(());
        }
        let Some(checkout) = &plan.checkout else {
            return Err(Failure {
                kind: FailureKind::Internal,
                message: format!("the unmerged branches of team {team} cannot be reached: no checkout is left"),
            });
        };
        let file = self.parts.store.home().removed_bundle(team);
        if let Some(parent) = file.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|error| internal("cannot make the bundles directory", &error))?;
        }
        let bundle = absolute(&file)?;
        let git = self.git_at(checkout, &plan.agent);
        let mut refs: Vec<String> = plan
            .bundled
            .iter()
            .map(|branch| format!("refs/heads/{}", branch.as_str()))
            .collect();
        for (task, head) in &plan.heads {
            let name = head_ref(task);
            git.set_ref(&name, head)
                .await
                .map_err(|error| internal("cannot keep the HEAD of a worktree", &error))?;
            refs.push(name);
        }
        git.bundle_refs(&bundle, &refs)
            .await
            .map_err(|error| internal("cannot write the bundle of the team", &error))?;
        git.bundle_verify(&bundle)
            .await
            .map_err(|error| internal("the bundle of the team does not verify, nothing was removed", &error))?;
        removal.bundle = Some(bundle);
        Ok(())
    }

    /// Closes the open pull requests of the team's branches, each with a comment that says why. Without GitHub or a
    /// checkout nothing is closed, and the reply says so.
    ///
    /// # Errors
    /// [`Failure`] when GitHub refuses; the pull requests closed before it stay closed, and nothing else changed.
    async fn close_team_pulls(&self, team: &TeamId, plan: &Plan, removal: &mut Removal) -> Result<(), Failure> {
        if plan.branches.is_empty() {
            return Ok(());
        }
        let Some(pulls) = self.pulls.as_ref() else {
            removal
                .left_behind
                .push("open pull requests were not looked for: GitHub is not configured for the daemon".to_owned());
            return Ok(());
        };
        let Some(checkout) = &plan.checkout else {
            removal.left_behind.push(
                "open pull requests were not looked for: no worktree of the repository is left to read its origin"
                    .to_owned(),
            );
            return Ok(());
        };
        let origin = self
            .git_at(checkout, &plan.agent)
            .origin_url()
            .await
            .map_err(|error| internal("cannot read the origin of the repository", &error))?;
        let slug =
            RepoSlug::from_remote_url(&origin).map_err(|error| internal("the origin of the repository", &error))?;
        let github = pulls
            .client(slug, &self.shutdown)
            .map_err(|error| internal("cannot make the GitHub client", &error))?;
        for branch in &plan.branches {
            let Some(pr) = github
                .find_open_pull_request(branch)
                .await
                .map_err(|error| internal(&format!("cannot look for the pull request of {branch}"), &error))?
            else {
                continue;
            };
            let comment = format!(
                "Closed by `agent remove`: team {team} was removed from the team-agents daemon, and its unmerged work is \
                 kept on the host. The branch {branch} stays on GitHub."
            );
            github
                .post_comment(pr.number, &comment)
                .await
                .map_err(|error| internal(&format!("cannot comment on pull request {}", pr.number), &error))?;
            let update = PullRequestUpdate {
                title: None,
                body: None,
                base: None,
                state: Some(StateChange::Close),
            };
            github
                .update_pull_request(pr.number, &update)
                .await
                .map_err(|error| internal(&format!("cannot close pull request {}", pr.number), &error))?;
            removal.closed_pull_requests.push(pr.number);
        }
        Ok(())
    }

    /// Marks the team done on the bus and names what the bus keeps of its tasks, which the harness cannot release: the
    /// reservations stay until they expire or someone releases them, and the wake-ups of the bus are not removed.
    async fn release_on_bus(&mut self, team: &TeamId, tasks: &[TaskId], removal: &mut Removal) {
        removal.left_behind.push(
            "the bus itself was neither read for wake-ups nor cleaned; unread messages and reservations remain"
                .to_owned(),
        );
        match self.parts.bus.inv_open().await {
            Ok(requests) => {
                for request in requests {
                    if tasks.contains(&request.from_task)
                        && let Err(error) = self
                            .fail_investigation(&request, "the requester's task ended", None)
                            .await
                    {
                        removal.left_behind.push(format!(
                            "investigation {} could not be closed: {}",
                            request.id,
                            error_chain(&error)
                        ));
                    }
                }
            }
            Err(error) => removal.left_behind.push(format!(
                "open investigations on the bus cannot be read: {}",
                error_chain(&error)
            )),
        }
        match self.parts.bus.helper_list(false).await {
            Ok(requests) => {
                for request in requests {
                    if tasks.contains(&request.from_task) {
                        let update = DelegationUpdate {
                            status: Some(DelegationStatus::Failed),
                            task: None,
                            summary: Some(format!("the requester's task ended: team {team} was removed")),
                        };
                        match self.parts.bus.helper_set(request.id, &update).await {
                            Ok(()) => self.forget_wait(&request).await,
                            Err(error) => removal.left_behind.push(format!(
                                "worker request {} could not be failed: {}",
                                request.id,
                                error_chain(&error)
                            )),
                        }
                    }
                }
            }
            Err(error) => removal.left_behind.push(format!(
                "open worker requests on the bus cannot be read: {}",
                error_chain(&error)
            )),
        }
        if let Err(error) = self.parts.bus.team_done(team).await {
            removal.left_behind.push(format!(
                "the team is not marked done on the bus: {}",
                error_chain(&error)
            ));
        }
        match self.parts.bus.status().await {
            Ok(status) => {
                for line in status.reservations {
                    if tasks.iter().any(|task| line.contains(task.as_str())) {
                        removal.left_behind.push(format!(
                            "reservation on the bus, kept until it expires or is released: {line}"
                        ));
                    }
                }
            }
            Err(error) => removal.left_behind.push(format!(
                "the reservations of the team on the bus cannot be read: {}",
                error_chain(&error)
            )),
        }
    }

    /// Forgets what the owner keeps for the team and its tasks: their wake-ups, their holds, their queued messages.
    fn forget_team(&mut self, team: &TeamId, tasks: &[TaskId]) {
        self.looks.remove(team);
        self.closed.remove(team);
        self.outbox.retain(|outbound| outbound.team != *team);
        let gone = |task: &TaskId| tasks.contains(task);
        self.wakes.retain(|task, _| !gone(task));
        self.human_pauses.retain(|task, _| !gone(task));
        self.hangs.retain(|task, _| !gone(task));
        self.reasons.retain(|task, _| !gone(task));
        self.leads_being_told.retain(|task| !gone(task));
        self.lead_marks.retain(|task, _| !gone(task));
        self.wake_counts.retain(|task, _| !gone(task));
        self.wake_notes.retain(|task, _| !gone(task));
        self.serving.retain(|task, _| !gone(task));
        self.agent_waits.retain(|task| !gone(task));
        self.account_waits.retain(|task| !gone(task));
        self.halts.retain(|task, _| !gone(task));
        self.stop_causes.retain(|task, _| !gone(task));
        self.holds.retain(|task, _| !gone(task));
        self.shift_tracking.gate_spans.retain(|task, _| !gone(task));
        self.incomplete.retain(|task, _| !gone(task));
        let unwatched: Vec<TaskId> = self.watched.iter().filter(|task| gone(task)).cloned().collect();
        for task in &unwatched {
            self.release_watch(task);
        }
        self.cancels.retain(|task, _| !gone(task));
        self.gate_stops.retain(|task, _| !gone(task));
        self.task_plans.retain(|task, _| !gone(task));
        self.deferred_targets.retain(|task, _| !gone(task));
        self.deferred_rounds.retain(|task, _| !gone(task));
        self.done_exempt.retain(|task| !gone(task));
        self.explicit_resumes.retain(|task| !gone(task));
        self.logged_tip_folds.retain(|(id, _)| id != team);
        self.watch.conflict_bases.retain(|(id, _), _| id != team);
        self.solo_splits.forget_tasks(tasks);
        self.checkpoints.plan_told.forget_tasks(tasks);
    }
}

/// Deletes the worktrees, the task directories and the local branches of a removed team, counting for each directory
/// the bytes read for it before the team left the state, or a fresh walk right before its removal when there are none.
/// A step that fails is named in `removal.left_behind`; nothing is ever deleted before its commits are in the bundle or
/// on GitHub. It runs off the owner's loop, so `git` for the plan's checkout is built before the job starts.
async fn delete_local(home: agent_runtime::store::Home, git: Option<Git>, plan: Plan, mut removal: Removal) -> Removal {
    for (task, dir, measured) in &plan.worktrees {
        let dir_path = dir.as_path().to_path_buf();
        // A directory without a `.git` entry is not a worktree of the repository (a document or art work kept
        // in the same place): it has no commits and nothing git would keep, so it is removed as a tree.
        let is_worktree = match exists(&dir_path.join(".git")).await {
            Ok(found) => found,
            Err(failure) => {
                removal
                    .left_behind
                    .push(format!("worktree of {task}: {}", failure.message));
                continue;
            }
        };
        let what = format!("worktree of {task}");
        let outcome = match (is_worktree, &git) {
            // A Git worktree whose repository checkout is gone cannot be removed; it is named without walking it,
            // because its bytes would only be discarded.
            (true, None) => {
                removal.left_behind.push(format!(
                    "{what} at {}: no repository checkout is available to remove this Git worktree",
                    dir.as_path().display()
                ));
                continue;
            }
            (false, _) => {
                let bytes = bytes_of(&mut removal, *measured, &what, &dir_path).await;
                remove_tree(dir_path)
                    .await
                    .map(|()| bytes)
                    .map_err(|error| error_chain(&error))
            }
            (true, Some(git)) => {
                let bytes = bytes_of(&mut removal, *measured, &what, &dir_path).await;
                git.worktree_remove(dir, RemoveMode::Force)
                    .await
                    .map(|()| bytes)
                    .map_err(|error| error_chain(&error))
            }
        };
        match outcome {
            Ok(bytes) => removal.freed_bytes = removal.freed_bytes.saturating_add(bytes),
            Err(cause) => removal
                .left_behind
                .push(format!("{what} at {}: {cause}", dir.as_path().display())),
        }
    }
    if let Some(git) = &git {
        for (task, _) in &plan.heads {
            if let Err(error) = git.delete_ref(&head_ref(task)).await {
                removal
                    .left_behind
                    .push(format!("kept HEAD of {task}: {}", error_chain(&error)));
            }
        }
        for branch in &plan.existing {
            match git.branch_delete(branch, DeleteMode::Force).await {
                Ok(()) => removal.branches.push(branch.clone()),
                Err(error) => removal
                    .left_behind
                    .push(format!("branch {branch}: {}", error_chain(&error))),
            }
        }
    } else if !plan.branches.is_empty() {
        removal
            .left_behind
            .push("branches not deleted: no worktree of the repository is left to reach them".to_owned());
    }
    for (task, dir, measured) in &plan.task_dirs {
        let bytes = bytes_of(&mut removal, *measured, &format!("task directory of {task}"), dir).await;
        match remove_task_tree(dir.clone()).await {
            Ok(()) => removal.freed_bytes = removal.freed_bytes.saturating_add(bytes),
            Err(error) => removal.left_behind.push(format!(
                "task directory of {task} at {}: {}",
                dir.display(),
                error_chain(&error)
            )),
        }
    }
    for (task, dir, measured) in &plan.check_builds {
        let bytes = bytes_of(
            &mut removal,
            *measured,
            &format!("check build directory of {task}"),
            dir,
        )
        .await;
        match agent_runtime::verification::remove_retained(dir.clone()).await {
            Ok(()) => removal.freed_bytes = removal.freed_bytes.saturating_add(bytes),
            Err(error) => removal.left_behind.push(format!(
                "check build directory of {task} at {}: {}",
                dir.display(),
                error_chain(&error)
            )),
        }
        remove_resource_base_rules(&home, task, &mut removal).await;
    }
    removal
}

/// Removes `AGENTS_HOME/resources/base-<task>.json` if present, recording any non-NotFound error in `removal`.
async fn remove_resource_base_rules(home: &agent_runtime::store::Home, task: &TaskId, removal: &mut Removal) {
    let base = home.resource_base_rules_file(task);
    if let Err(error) = tokio::fs::remove_file(&base).await
        && error.kind() != std::io::ErrorKind::NotFound
    {
        removal.left_behind.push(format!(
            "resource rules of {task} at {}: {}",
            base.display(),
            error_chain(&error)
        ));
    }
}

/// The bytes a removal counts for one directory: the ones read before the team left the state, or a fresh walk right
/// before its deletion when there are none.
async fn bytes_of(removal: &mut Removal, measured: Option<u64>, what: &str, path: &Path) -> u64 {
    match measured {
        Some(bytes) => bytes,
        None => measure_before_delete(removal, what, path).await,
    }
}

/// Measures `path` just before its deletion: a directory that cannot be measured is named in `left_behind` and counted
/// as none, so a failure to measure never stops the deletion of what is left.
async fn measure_before_delete(removal: &mut Removal, what: &str, path: &Path) -> u64 {
    match size_of(path.to_path_buf()).await {
        Ok(bytes) => bytes,
        Err(failure) => {
            removal.left_behind.push(format!(
                "{what} at {}: not measured: {}",
                path.display(),
                failure.message
            ));
            0
        }
    }
}

#[cfg(test)]
mod tests;
