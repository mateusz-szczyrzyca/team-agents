//! What becomes of the result of a worker: its check, the bringing over of its commit and the answer to the requester.
//!
//! When a worker's run ends `STATUS: DONE`, [`Owner::keep_worker_result`] writes the request to a file of the worker's
//! task directory and the next look at the team settles it, stage by stage, writing the file again after each stage:
//! the harness checks the worker's captured commit in a verification checkout, [`decide`] says what the result is worth,
//! a good result is brought over to the requester's branch, and the requester is told. A daemon that stops between two stages
//! goes on from the stage the file names, so that the check runs once and a commit is brought over once.

mod again;

pub(super) use self::again::Again;

use std::path::{Path, PathBuf};
use std::str::FromStr;

use agent_core::config::AbsolutePath;
use agent_core::decide::worker_result::{CheckOutcome, Elsewhere, Facts, Scope, Verdict, WorkerEnding, Wrong, decide};
use agent_core::ids::{AgentName, ItemId, TaskId, TeamId};
use agent_core::kinds::Role;
use agent_core::log::LogEvent;
use agent_core::plan::Check;
use agent_core::plan::judge::{CheckRun, JudgementState, check_run};
use agent_core::state::{CommitId, InvalidCommitId, StopCause, Timestamp};
use agent_runtime::agentbus::{
    DelegationRequest, DelegationStatus, DelegationUpdate, FailureClass, HelperRated, HelperVerdict, OwnedOutcome,
    RequestId,
};
use agent_runtime::git::{BringOver, CommitIdentity, Git, Revision};
use agent_runtime::plan::check::{
    CheckContext, JudgementResult, execute_request_check, execute_verified_request_check, read_check_tail,
    request_check_outcome,
};
use agent_runtime::process::error_chain;
use agent_runtime::request_workspace::{self, CompleteError, RequestWorkspace, WorkspaceError};
use agent_runtime::team_prompts::TeamPrompts;
use agent_runtime::worker_request::{
    Checked, Found, Pending, PendingError, Settlement, Stage, is_set_aside, pending_path, read_pending_each,
    request_of_file, set_aside, write_pending,
};

use super::check_checkout::{
    CheckoutSettings, JudgedCheckoutError, checkout_of_commit_with_git, close_checkout, verification_identity,
};
use super::request_end::{EndOutcome, EndedRequest};
use super::teams::{Outbound, Served, is_transient};
use super::{Owner, OwnerError};
use crate::daemon::team::{BusJob, BusNotice, NoticeRenderError};

/// What the requester reads of a check's output when the check printed nothing.
const NO_OUTPUT: &str = "(the check printed nothing)";

/// A request whose check runs in the background: what is kept of it until the check ends.
#[derive(Debug)]
pub(super) struct Checking {
    /// The task directory of the worker, where the file of the request is.
    task_dir: PathBuf,
    /// The request as its file has it: the stage `Ended`.
    pending: Pending,
    /// What is known of the result before the check.
    checked: Checked,
}

impl Checking {
    /// The worker whose files must survive until this check has been joined.
    pub(super) fn task(&self) -> &TaskId {
        &self.pending.worker_task
    }

    /// The team the checked request belongs to.
    pub(super) fn team(&self) -> &TeamId {
        &self.pending.team
    }
}

/// What reading a request and the worker's worktree came to.
enum Gathered {
    /// The bus cannot say now: the request is tried again at the next look.
    Later,
    /// The bus has no such request: its file is dropped.
    Gone,
    /// The result is wrong before any check: the reasons.
    Wrong(Checked, Vec<String>),
    /// The result is to be checked with `text`, for the step `step`, in the background.
    Check(Checked, ItemId, String),
    /// There is no check to run.
    Checked(Checked),
}

/// What the files of a request, as the bus has them, say it asks for.
fn scope_of(files: &[String]) -> Scope {
    if files.is_empty() { Scope::Facts } else { Scope::Files }
}

/// The facts of a result for [`decide`], as of a first try that has no other worker to go to: the caller sets the try, the
/// tries and the worker the second try could go to.
fn facts_of(checked: &Checked, run_seconds: u64, limit_seconds: u64) -> Facts {
    Facts {
        ending: WorkerEnding::Done,
        check: checked
            .found
            .as_ref()
            .map_or(CheckOutcome::Absent, |found| found.outcome),
        changed_outside_files: !checked.outside.is_empty(),
        past_seconds: limit_seconds > 0 && run_seconds > limit_seconds,
        scope: scope_of(&checked.files),
        try_number: 1,
        tries: 1,
        elsewhere: Elsewhere::None,
    }
}

/// Whether a run observed without a status was stopped for lasting at or past `limit_seconds`.
fn stopped_past_seconds(ending: WorkerEnding, run_seconds: u64, limit_seconds: u64) -> bool {
    ending == WorkerEnding::NoStatus && limit_seconds > 0 && run_seconds >= limit_seconds
}

/// The reasons a result is wrong, in the words the requester reads.
fn reasons_of(checked: &Checked, wrong: &[Wrong], limit_seconds: u64) -> Vec<String> {
    wrong
        .iter()
        .map(|wrong| match wrong {
            Wrong::EndedOtherwise(_) => "the worker did not end its run with STATUS: DONE".to_owned(),
            Wrong::CheckFailed => match &checked.found {
                Some(found) => format!(
                    "the check `{}` failed{}",
                    found.line,
                    found
                        .reason
                        .as_ref()
                        .map_or_else(String::new, |reason| format!(" ({reason})"))
                ),
                None => "the check failed".to_owned(),
            },
            Wrong::CheckTimedOut => "the check ran past its time limit".to_owned(),
            Wrong::OutsideFiles => format!(
                "the worker changed files the request did not name: {}",
                checked.outside.join(", ")
            ),
            Wrong::NoCommit => "the worker committed nothing, so there is nothing to bring over".to_owned(),
            Wrong::NoCheck => "the request names files but no check, so nothing shows the commit right".to_owned(),
            Wrong::PastSeconds => format!("the worker's run lasted past {limit_seconds} seconds"),
        })
        .collect()
}

impl Owner {
    /// Keeps the request `served` of `team`, whose worker's run ended `STATUS: DONE` with the report `summary`, for the
    /// next look at the team to settle.
    ///
    /// # Errors
    /// [`OwnerError`] when the clock gives a time that cannot be recorded; [`PendingError`] when the file cannot be written.
    pub(super) fn keep_worker_result(
        &mut self,
        team: &TeamId,
        served: &Served,
        worker_task: &TaskId,
        summary: String,
    ) -> Result<(), PendingError> {
        let pending = self.pending_for(team, served, worker_task, summary, Stage::Ended)?;
        let task_dir = self.parts.store.home().task_dir(worker_task);
        if let Err(source) = std::fs::create_dir_all(&task_dir) {
            return Err(PendingError::Write { path: task_dir, source });
        }
        write_pending(&task_dir, &pending)
    }

    /// The pending result of `served` at `stage`, with the seconds its run lasted so far.
    fn pending_for(
        &self,
        team: &TeamId,
        served: &Served,
        worker_task: &TaskId,
        summary: String,
        stage: Stage,
    ) -> Result<Pending, PendingError> {
        let now = Timestamp::now(&self.parts.clock).map_err(PendingError::Clock)?;
        let elapsed = now.as_utc() - served.started.as_utc();
        Ok(Pending {
            request: served.request,
            team: team.clone(),
            requester: served.requester.clone(),
            requester_task: served.requester_task.clone(),
            worker: served.worker.clone(),
            worker_task: worker_task.clone(),
            summary,
            run_seconds: u64::try_from(elapsed.whole_seconds()).unwrap_or(0),
            base: served.base.clone(),
            stage,
        })
    }

    /// Keeps the request of a stopped run as a wrong result for the next look.
    ///
    /// # Errors
    /// [`OwnerError`] when the clock or the bus cannot be read or the file cannot be written.
    pub(super) async fn keep_stopped_result(
        &mut self,
        team: &TeamId,
        served: &Served,
        worker_task: &TaskId,
        summary: String,
        stop_cause: StopCause,
    ) -> Result<(), OwnerError> {
        let mut pending = self.pending_for(team, served, worker_task, summary, Stage::Ended)?;
        let step = match self.parts.bus.helper_work(served.request).await {
            Ok(work) => work.step,
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::BusDown.as_str(),
                    request = %served.request,
                    error = %error_chain(&error),
                    "the step of a stopped worker request cannot be read: the requester is told without it"
                );
                None
            }
        };
        let checked = Checked {
            step,
            files: Vec::new(),
            head: None,
            committed: false,
            outside: Vec::new(),
            found: None,
        };
        // The bound belongs to the repository the request works for: its rules file holds its own limits.
        let workers = self.worker_settings_of(&pending.team);
        let limit = workers.seconds();
        let mut facts = facts_of(&checked, pending.run_seconds, limit);
        facts.ending = WorkerEnding::NoStatus;
        facts.past_seconds = stop_cause == StopCause::WorkerSeconds;
        let tried = self.try_of(&pending);
        facts.try_number = tried.number;
        facts.tries = workers.tries();
        facts.elsewhere = self.elsewhere_of(&pending).await;
        let human_reason = (stop_cause == StopCause::Human).then(|| "the human stopped the worker's run".to_owned());
        let reasons = |wrong: &[Wrong]| match &human_reason {
            Some(reason) => vec![reason.clone()],
            None => reasons_of(&checked, wrong, limit),
        };
        let settlement = match decide(&facts) {
            Verdict::GiveToAnother { wrong } => self.wrong_settlement(&pending, reasons(&wrong), true),
            Verdict::Return { wrong } => self.wrong_settlement(&pending, reasons(&wrong), false),
            Verdict::Accept => self.wrong_settlement(&pending, reasons(&[Wrong::PastSeconds]), false),
        };
        pending.stage = Stage::Settled {
            checked: Box::new(checked),
            settlement,
        };
        let task_dir = self.parts.store.home().task_dir(worker_task);
        if let Err(source) = std::fs::create_dir_all(&task_dir) {
            return Err(PendingError::Write { path: task_dir, source }.into());
        }
        write_pending(&task_dir, &pending)?;
        if let Stage::Settled { checked, settlement } = &pending.stage {
            self.log_request_end(
                EndedRequest::from(&pending),
                checked.step.map(|step| step.to_string()),
                EndOutcome::Settled(settlement),
            )
            .await;
        }
        Ok(())
    }

    /// The worktree path of `task`, a task of `team`, as an absolute path; `None` when the team is unknown or the path
    /// cannot be represented. The directory itself is not checked: callers that need an existing worktree inspect it.
    pub(super) fn worktree_of_task(&self, team: &TeamId, task: &TaskId) -> Option<AbsolutePath> {
        let path = self.worker_worktree(team, task)?;
        AbsolutePath::from_str(path.to_str()?).ok()
    }

    /// The git handle of the worktree of `task`, a task of `team`, for `agent`; `None` when the team is unknown or the
    /// path cannot be represented. The directory itself is not checked; see [`Self::worktree_of_task`].
    pub(super) fn git_of(&self, team: &TeamId, task: &TaskId, agent: &AgentName) -> Option<Git> {
        let worktree = self.worktree_of_task(team, task)?;
        Some(self.task_git_for(task, &worktree, agent))
    }

    /// The worktree of `task`, a task of `team`.
    fn worker_worktree(&self, team: &TeamId, task: &TaskId) -> Option<PathBuf> {
        let repo = self.parts.state.team(team)?.repo().clone();
        Some(self.parts.store.home().worktree_dir(&repo, task))
    }

    /// The commit the worktree of the worker task `task` is at, as text.
    pub(super) async fn worker_head(&self, team: &TeamId, task: &TaskId, agent: &AgentName) -> Option<String> {
        let worktree = self.worktree_of_task(team, task)?;
        match tokio::fs::metadata(worktree.as_path()).await {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => return None,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
            Err(error) => {
                // The worktree could not be inspected; `start::plan` checks the directory and reports the start failure.
                tracing::debug!(%task, path = %worktree.as_path().display(), %error, "cannot inspect worker worktree before reading HEAD");
                return None;
            }
        }
        let git = self.task_git_for(task, &worktree, agent);
        git.rev_parse(&Revision::Head).await.ok().map(|head| head.to_string())
    }

    /// The round the requester's last run worked for, which a snapshot of its worktree is kept under.
    pub(super) fn requester_round(&self, team: &TeamId, task: &TaskId) -> Option<agent_core::ids::RoundId> {
        let (_, member) = self.parts.state.team(team)?.find(task)?;
        member.runs().last()?.rounds().first().cloned()
    }

    /// Settles the requests of the workers of `team` whose runs ended: one stage after another, each written down before
    /// the next, and the answer at the end. A stage the bus cannot take now is tried again at the next look; a file that
    /// cannot be read is told once and left alone.
    ///
    /// # Errors
    /// [`OwnerError`] when the clock or the state fails.
    pub(super) async fn settle_worker_results(&mut self, team: &TeamId) -> Result<(), OwnerError> {
        let Some(found) = self.parts.state.team(team) else {
            return Ok(());
        };
        let workers: Vec<(TaskId, AgentName)> = found
            .crew()
            .roster()
            .into_iter()
            .filter(|(role, _)| *role == Role::Worker)
            .map(|(_, member)| (member.task().clone(), member.agent().agent_name()))
            .collect();
        for (task, worker) in workers {
            let task_dir = self.parts.store.home().task_dir(&task);
            let read = match read_pending_each(&task_dir).await {
                Ok(read) => read,
                Err(error) => {
                    self.tell_unreadable_once(&error);
                    continue;
                }
            };
            for item in read {
                match item {
                    Ok(pending) => {
                        if self
                            .request_checking
                            .values()
                            .any(|checking| checking.pending.request == pending.request)
                        {
                            continue;
                        }
                        self.settle_one(&task_dir, pending, None).await?;
                    }
                    Err(error) => self.settle_damaged(team, &task, &worker, error).await?,
                }
            }
        }
        // The requests of the non-crew workers, whose workspaces are recorded in the members' task directories, are
        // settled from their records: the same stages, with the workspace as context, and the workspace released when
        // the request is settled.
        self.settle_workspace_results(team).await
    }

    /// Settles the requests of the workers of the pool, whose workspaces are recorded in the task directories of the
    /// members of `team`: each record is settled with its pending, and a record that cannot be read is told once and
    /// left alone, so that one damaged file does not hide the others.
    ///
    /// # Errors
    /// [`OwnerError`] when the clock or the state fails.
    async fn settle_workspace_results(&mut self, team: &TeamId) -> Result<(), OwnerError> {
        let Some(found) = self.parts.state.team(team) else {
            return Ok(());
        };
        let member_tasks: Vec<TaskId> = found
            .crew()
            .roster()
            .into_iter()
            .map(|(_, member)| member.task().clone())
            .collect();
        for requester_task in member_tasks {
            let task_dir = self.parts.store.home().task_dir(&requester_task);
            let read = match request_workspace::read_each(&task_dir).await {
                Ok(read) => read,
                Err(error) => {
                    self.tell_workspace_unreadable_once(&error);
                    continue;
                }
            };
            for item in read {
                match item {
                    Ok(record) => self.settle_workspace_one(team, &record).await?,
                    Err(error) => self.tell_workspace_unreadable_once(&error),
                }
            }
        }
        Ok(())
    }

    /// Settles the request whose workspace `record` keeps: a request that was answered leaves only a record, which is
    /// released; a `Working` record whose pending is already present is completed and settled; a record at `Ended`
    /// without a pending is a leftover of a settled request, released. The pending and the record must name the same
    /// request, worker task, requester and requester task before any record path is used or the workspace is released; a
    /// mismatch is a damaged file, set aside and told once, and the workspace is never released on its behalf.
    ///
    /// # Errors
    /// [`OwnerError`] when the clock or the state fails.
    async fn settle_workspace_one(&mut self, team: &TeamId, record: &RequestWorkspace) -> Result<(), OwnerError> {
        // A request that was answered is answered once: what is left of it is only its record, which is released.
        if self.answered_requests.contains(&record.record().request) {
            return self.release_workspace(team, record).await;
        }
        let worker_dir = self.parts.store.home().task_dir(&record.record().worker_task);
        let read = match read_pending_each(&worker_dir).await {
            Ok(read) => read,
            Err(error) => {
                self.tell_unreadable_once(&error);
                return Ok(());
            }
        };
        // The pending of the record's request, and a damaged file of it, if one is there.
        let mut pending = None;
        let mut damaged = None;
        for item in read {
            match item {
                Ok(found) if found.request == record.record().request => pending = Some(found),
                Err(error) if error.path().and_then(request_of_file) == Some(record.record().request) => {
                    damaged = Some(error);
                }
                _ => {}
            }
        }
        // A `Working` record without a pending is the worker still working: nothing to settle. A record at `Ended`
        // without a pending is a leftover of a settled request, and its workspace is released. A damaged pending is set
        // aside and told once; the workspace of such a request is quarantined and never released, however long the
        // quarantine lasts and even after a daemon restart (a missing pending alone never means the workspace may go).
        let Some(pending) = pending else {
            if let Some(error) = damaged {
                return self.settle_workspace_damaged(record, &error).await;
            }
            if record.record().stage == request_workspace::Stage::Ended {
                // A pending that was set aside is kept under a `*.damaged` name in the worker's task directory; that is
                // the quarantine marker. A leftover of a safely settled request leaves no such file.
                if is_set_aside(&worker_dir, record.record().request).await? {
                    return Ok(());
                }
                return self.release_workspace(team, record).await;
            }
            return Ok(());
        };
        // The pending must belong to this team and name the record's worker, task and requester before any
        // record path is used or the workspace is released; a mismatch is a damaged file.
        if (pending.worker != record.record().worker
            && !(self
                .owned_journal(&pending.requester_task, pending.request)
                .await?
                .is_some()
                && self.owns_observed_result(&pending).await?))
            || pending.team != *team
            || pending.worker_task != record.record().worker_task
            || pending.requester != record.record().requester
            || pending.requester_task != record.record().requester_task
        {
            let error = PendingError::Mismatch {
                path: pending_path(&worker_dir, pending.request),
                found: pending.request.number(),
            };
            return self.settle_workspace_damaged(record, &error).await;
        }
        // A `Working` record whose pending is already present is completed before it is settled: a daemon stopped
        // between the completion's two writes, or the record of the old open form.
        let workspace = if record.record().stage == request_workspace::Stage::Working {
            // The completion writes files; it must not run on the async worker thread, so it is moved to a blocking
            // thread over owned values. A failure of the completion (an I/O error, or a panic on the blocking thread)
            // is told once and leaves the record `Working` to be tried again at the next look.
            let home = self.parts.store.home().clone();
            let mut completed = record.clone();
            let pending = pending.clone();
            let joined = tokio::task::spawn_blocking(move || {
                request_workspace::complete(&home, &mut completed, &pending).map(|()| completed)
            })
            .await;
            match joined {
                Ok(Ok(completed)) => completed,
                Ok(Err(error)) => {
                    self.tell_complete_once(record.record().request, &error);
                    return Ok(());
                }
                Err(error) => {
                    self.tell_complete_panic_once(record.record().request, &error);
                    return Ok(());
                }
            }
        } else {
            record.clone()
        };
        if self
            .request_checking
            .values()
            .any(|checking| checking.pending.request == pending.request)
        {
            return Ok(());
        }
        self.settle_one(&worker_dir, pending, Some(&workspace)).await
    }

    /// The pending of a request's workspace cannot be used with its record: its file is set aside and kept, and the
    /// fault is told once, with the file's name. The workspace of the request is never released on its behalf.
    ///
    /// # Errors
    /// [`OwnerError`] never today; the stage's loop takes this error type.
    async fn settle_workspace_damaged(
        &mut self,
        record: &RequestWorkspace,
        error: &PendingError,
    ) -> Result<(), OwnerError> {
        let Some(path) = error.path().map(Path::to_owned) else {
            self.tell_unreadable_once(error);
            return Ok(());
        };
        let aside = match set_aside(&path).await {
            Ok(aside) => aside,
            Err(failure) => {
                self.tell_unreadable_once(error);
                tracing::warn!(
                    event = LogEvent::WorkerRequestDamaged.as_str(),
                    request = %record.record().request,
                    error = %error_chain(&failure),
                    "the damaged pending of a request's workspace cannot be set aside: it is left as it is"
                );
                return Ok(());
            }
        };
        if self.unreadable_requests.insert(error.to_string()) {
            tracing::warn!(
                event = LogEvent::WorkerRequestDamaged.as_str(),
                request = %record.record().request,
                file = ?path,
                kept_as = ?aside,
                error = %error_chain(error),
                "the pending of a request's workspace cannot be used: it is set aside, and the workspace is never released on its behalf"
            );
        }
        Ok(())
    }

    /// Says once, in the log, that a record of a request's workspace cannot be read: the daemon goes on without it, and
    /// the file is left alone.
    fn tell_workspace_unreadable_once(&mut self, error: &WorkspaceError) {
        if self.unreadable_requests.insert(error.to_string()) {
            tracing::warn!(
                event = LogEvent::WorkerRequestDamaged.as_str(),
                error = %error_chain(error),
                "the record of a request's workspace cannot be read: it is left as it is and the daemon goes on without it"
            );
        }
    }

    /// Says once, in the log, that a request's workspace cannot be completed: the record stays `Working` and the next
    /// look completes it again.
    fn tell_complete_once(&mut self, request: RequestId, error: &CompleteError) {
        if self.unreadable_requests.insert(error.to_string()) {
            tracing::warn!(
                event = LogEvent::WorkerRequestDamaged.as_str(),
                request = %request,
                error = %error_chain(error),
                "a request's workspace cannot be completed: it is tried again at the next look"
            );
        }
    }

    /// Tells once, for `request`, that its completion on a blocking thread panicked: nothing was completed, so the
    /// record stays `Working` and the request is tried again at the next look, without panicking the owner.
    fn tell_complete_panic_once(&mut self, request: RequestId, error: &tokio::task::JoinError) {
        let reason = format!("the completion of the workspace of {request} panicked: {error}");
        if self.unreadable_requests.insert(reason.clone()) {
            tracing::warn!(
                event = LogEvent::WorkerRequestDamaged.as_str(),
                request = %request,
                error = %reason,
                "a request's workspace completion panicked: it is tried again at the next look"
            );
        }
    }

    /// Releases the workspace `record` of a settled request of `team`: its worktree and its branch are removed and the
    /// record dropped, in the requester's repository, through the requester's git. A release that cannot finish is told
    /// once and tried again at the next look, from the record that stays.
    ///
    /// # Errors
    /// [`OwnerError`] when the clock or the state fails.
    async fn release_workspace(&mut self, team: &TeamId, record: &RequestWorkspace) -> Result<(), OwnerError> {
        // The job's last checkpoint must be an end, or a restart of the daemon takes the job up again with a worktree that
        // is about to be gone.
        self.job_ended(
            &record.record().worker_task,
            agent_core::history::CheckpointCause::RunEnded,
        )
        .await;
        // An agent stage check's workspace is released through the stage's source, which prepared it, and only a
        // request of an earlier daemon or an ordinary request falls back to the requester's worktree, then to the
        // repository's checkout when the requester's worktree is gone after a merge.
        let identity = CommitIdentity::for_agent(self.parts.settings.config.git(), &record.record().requester);
        let git = if let Some(source) = self.stage_agents.source_of(record.record().request).cloned() {
            Some(self.git_for_checkout(&source, identity))
        } else {
            let requester_git = if let Some(worktree) = self.worktree_of_task(team, &record.record().requester_task) {
                match tokio::fs::try_exists(worktree.as_path()).await {
                    Ok(true) => {
                        Some(self.task_git_for(&record.record().requester_task, &worktree, &record.record().requester))
                    }
                    Ok(false) => None,
                    Err(error) => {
                        tracing::warn!(
                            event = LogEvent::WorkerRequestDamaged.as_str(),
                            request = %record.record().request,
                            path = %worktree.as_path().display(),
                            error = %error_chain(&error),
                            "the requester's worktree cannot be looked at: using the repository checkout"
                        );
                        None
                    }
                }
            } else {
                None
            };
            if let Some(git) = requester_git {
                Some(git)
            } else {
                self.repository_git_for_release(team, record, identity).await
            }
        };
        let Some(git) = git else {
            if self
                .unreadable_requests
                .insert(format!("release {}", record.record().request.number()))
            {
                tracing::warn!(
                    event = LogEvent::WorkerRequestDamaged.as_str(),
                    request = %record.record().request,
                    "the requester's worktree of a settled request cannot be reached: the workspace is left to be released again"
                );
            }
            return Ok(());
        };
        if let Err(error) = request_workspace::release(self.parts.store.home(), &git, record).await
            && self
                .unreadable_requests
                .insert(format!("release {}", record.record().request.number()))
        {
            tracing::warn!(
                event = LogEvent::WorkerRequestDamaged.as_str(),
                request = %record.record().request,
                error = %error_chain(&error),
                "the workspace of a settled request cannot be released: it is tried again at the next look"
            );
        }
        Ok(())
    }

    /// The git handle of the repository checkout to release `record` through when neither the stage's source nor the
    /// requester's worktree can be used: the recorded checkout when it exists, else another worktree of the repository,
    /// never the worker's own worktree that is about to be removed.
    async fn repository_git_for_release(
        &self,
        team: &TeamId,
        record: &RequestWorkspace,
        identity: CommitIdentity,
    ) -> Option<Git> {
        let repo = self.parts.state.team(team)?.repo().clone();
        let checkout = match self.recorded_checkout_of_repo(&repo).await {
            Some(checkout) => Some(checkout),
            None => self.checkout_of_repo(&repo).await.filter(|checkout| {
                checkout.as_path()
                    != self
                        .parts
                        .store
                        .home()
                        .worktree_dir(&record.record().requester_repo, &record.record().worker_task)
                        .as_path()
            }),
        };
        checkout.map(|checkout| self.git_for_checkout(&checkout, identity))
    }

    /// Settles a request whose file cannot be used (cut short, unknown field, cannot be read): it is the fault of that one
    /// request. The file is set aside, kept, the fault is logged with the file's name, and the requester is told that the
    /// result of the worker cannot be judged — a wrong result — through a settled file of its own, so that the answer
    /// goes out as every other one does, once, also across a restart. The other requests and the owner go on.
    async fn settle_damaged(
        &mut self,
        team: &TeamId,
        worker_task: &TaskId,
        worker: &AgentName,
        error: PendingError,
    ) -> Result<(), OwnerError> {
        let Some(path) = error.path().map(Path::to_owned) else {
            self.tell_unreadable_once(&error);
            return Ok(());
        };
        let request = request_of_file(&path);
        // The requests the file speaks for: the one its name says and, when it holds another, that one too. What the bus knows
        // of each says who is to be told. A bus that cannot say now is asked again at the next look, before anything is moved.
        let mut named = Vec::new();
        named.extend(request);
        if let PendingError::Mismatch { found, .. } = &error
            && Some(RequestId::new(*found)) != request
        {
            named.push(RequestId::new(*found));
        }
        let mut known = Vec::new();
        for asked in named {
            match self.parts.bus.helper_get(asked).await {
                Ok(got) => known.push((asked, got)),
                Err(failure) if failure.class() == Some(FailureClass::NotFound) => {}
                Err(failure) => {
                    self.tell_unreadable_once(&error);
                    tracing::warn!(
                        event = LogEvent::BusDown.as_str(),
                        file = ?path,
                        error = %error_chain(&failure),
                        "who asked for a request whose file is damaged cannot be read now: it is tried again at the next look"
                    );
                    return Ok(());
                }
            }
        }
        let aside = match set_aside(&path).await {
            Ok(aside) => aside,
            Err(failure) => {
                self.tell_unreadable_once(&error);
                tracing::warn!(
                    event = LogEvent::WorkerRequestDamaged.as_str(),
                    file = ?path,
                    error = %error_chain(&failure),
                    "the damaged file of a worker's request cannot be set aside: it is left as it is"
                );
                return Ok(());
            }
        };
        tracing::warn!(
            event = LogEvent::WorkerRequestDamaged.as_str(),
            team = %team,
            task = %worker_task,
            file = ?path,
            kept_as = ?aside,
            request = ?request.map(|request| request.to_string()),
            error = %error_chain(&error),
            "the file of a worker's request cannot be used: it is set aside and the request is settled as a wrong result"
        );
        for (asked, got) in known {
            self.settle_unusable((team, worker_task, worker), (asked, &got), (&path, &aside, &error))
                .await?;
        }
        Ok(())
    }

    /// Settles the request `asked` of a file that cannot be used as a wrong result, when the bus has it running for the worker:
    /// one that was answered already is not answered again.
    async fn settle_unusable(
        &mut self,
        (team, worker_task, worker): (&TeamId, &TaskId, &AgentName),
        (request, known): (RequestId, &DelegationRequest),
        (path, aside, error): (&Path, &Path, &PendingError),
    ) -> Result<(), OwnerError> {
        if !is_running_for(known, worker_task, worker) {
            return Ok(());
        }
        let step = match self.parts.bus.helper_work(request).await {
            Ok(work) => work.step,
            Err(failure) => {
                tracing::warn!(
                    event = LogEvent::BusDown.as_str(),
                    request = %request,
                    error = %error_chain(&failure),
                    "the step of a request whose file is damaged cannot be read: the requester is told without it"
                );
                None
            }
        };
        let pending = returned_for_damage(
            (team, worker_task, worker),
            (request, known),
            step,
            damage_reason(path, aside, error),
        );
        let task_dir = self.parts.store.home().task_dir(worker_task);
        // Kept first, so that an answer the bus cannot take now is tried again at the next look.
        match write_pending(&task_dir, &pending) {
            Ok(()) => {
                // The end is decided and kept here: `settle_one` answers it, and also replays a kept settlement after a
                // restart, so it does not tell it.
                if let Stage::Settled { checked, settlement } = &pending.stage {
                    self.log_request_end(
                        EndedRequest::from(&pending),
                        checked.step.map(|step| step.to_string()),
                        EndOutcome::Settled(settlement),
                    )
                    .await;
                }
                self.settle_one(&task_dir, pending, None).await
            }
            Err(failure) => self.settle_unkept(&task_dir, pending, &failure).await,
        }
    }

    /// Says once, in the log, that a request of a worker cannot be read: the daemon goes on without it.
    fn tell_unreadable_once(&mut self, error: &PendingError) {
        if self.unreadable_requests.insert(error.to_string()) {
            tracing::warn!(
                event = LogEvent::WorkerRequestDamaged.as_str(),
                error = %error_chain(error),
                "the file of a worker's request cannot be read: it is left as it is and the daemon goes on without it"
            );
        }
    }

    /// Takes `pending` through the stages that remain. When the request was served in `workspace`, the stages use the
    /// workspace's worktree for the check and its base for the commit the worker started from, and the workspace is
    /// released when the request is settled.
    async fn settle_one(
        &mut self,
        task_dir: &Path,
        mut pending: Pending,
        workspace: Option<&RequestWorkspace>,
    ) -> Result<(), OwnerError> {
        // A request that was answered is answered once: what is left of it is only a file that could not be removed.
        if self.answered_requests.contains(&pending.request) {
            return self.drop_settled(task_dir, &pending, workspace).await;
        }
        // An agent stage check is settled by the stage-check settlement, not as a worker result; an answer of an
        // earlier daemon is dropped there without a record.
        if Box::pin(self.stage_agent_settled(task_dir, &pending, workspace)).await? {
            return Ok(());
        }
        loop {
            let next = match &pending.stage {
                Stage::Ended | Stage::Checked(_) if !self.still_the_workers(&pending).await? => {
                    return self.drop_settled(task_dir, &pending, workspace).await;
                }
                Stage::Ended => match self.gather_request(&pending, workspace).await {
                    Gathered::Later => return Ok(()),
                    Gathered::Gone => {
                        tracing::warn!(
                            event = LogEvent::BusDown.as_str(),
                            request = %pending.request,
                            "the bus has no such request any more: the result of the worker is dropped"
                        );
                        Self::drop_pending(task_dir, pending.request);
                        if let Some(record) = workspace {
                            self.release_workspace(&pending.team, record).await?;
                        }
                        return Ok(());
                    }
                    Gathered::Wrong(checked, mut reasons) => {
                        let ending = self
                            .owned_journal(&pending.requester_task, pending.request)
                            .await?
                            .and_then(|journal| journal.ending());
                        // The bound belongs to the repository the request works for: its rules file holds it.
                        let limit = self.worker_settings_of(&pending.team).seconds();
                        let stopped_past =
                            ending.is_some_and(|ending| stopped_past_seconds(ending, pending.run_seconds, limit));
                        let declared_failure =
                            ending.is_some_and(|ending| matches!(ending, WorkerEnding::Failed | WorkerEnding::Cannot));
                        let again = (declared_failure || stopped_past)
                            && matches!(
                                self.settle_result(&pending, &checked, workspace).await,
                                Settlement::Again { .. }
                            );
                        if stopped_past {
                            reasons.extend(reasons_of(&checked, &[Wrong::PastSeconds], limit));
                        }
                        let settlement = self.wrong_settlement(&pending, reasons, again);
                        Stage::Settled {
                            checked: Box::new(checked),
                            settlement,
                        }
                    }
                    Gathered::Checked(checked) => Stage::Checked(Box::new(checked)),
                    Gathered::Check(checked, step, text) => {
                        self.start_request_check(task_dir, pending, checked, step, text, workspace);
                        return Ok(());
                    }
                },
                Stage::Checked(checked) => {
                    let settlement = self.settle_result(&pending, checked, workspace).await;
                    Stage::Settled {
                        checked: checked.clone(),
                        settlement,
                    }
                }
                Stage::Settled {
                    settlement: Settlement::Again { reasons },
                    ..
                } => {
                    if self.give_again(&pending, reasons).await?
                        || (workspace.is_some() && self.again.contains_key(&pending.request))
                    {
                        return self.drop_settled(task_dir, &pending, workspace).await;
                    }
                    return Ok(());
                }
                Stage::Settled { checked, settlement } => {
                    // The durable final settlement carries the retry causes; its notice must not expose a live try.
                    // Keep the pending settlement until delivery succeeds so a crash can still replay it.
                    Self::drop_try(task_dir, pending.request);
                    if self.answer_requester(&pending, checked, settlement).await? {
                        self.answered_requests.insert(pending.request);
                        return self.drop_settled(task_dir, &pending, workspace).await;
                    }
                    return Ok(());
                }
            };
            pending.stage = next;
            if let Err(error) = write_pending(task_dir, &pending) {
                return self.settle_unkept(task_dir, pending, &error).await;
            }
            // The end is decided and kept: it is told here and nowhere else, so a file read again after a restart, which
            // goes through the arms above, is not told twice.
            if let Stage::Settled { checked, settlement } = &pending.stage {
                self.log_request_end(
                    EndedRequest::from(&pending),
                    checked.step.map(|step| step.to_string()),
                    EndOutcome::Settled(settlement),
                )
                .await;
            }
        }
    }

    /// Removes the file of `pending` from `task_dir` and, when the request was served in a workspace, releases the
    /// workspace: a settled request leaves nothing behind but the record, which is released.
    ///
    /// # Errors
    /// [`OwnerError`] when the clock or the state fails.
    pub(in crate::daemon::owner) async fn drop_settled(
        &mut self,
        task_dir: &Path,
        pending: &Pending,
        workspace: Option<&RequestWorkspace>,
    ) -> Result<(), OwnerError> {
        self.drop_pending_once(task_dir, pending.request);
        if let Some(record) = workspace {
            self.release_workspace(&pending.team, record).await?;
        }
        Ok(())
    }

    /// A stage of `pending` cannot be written: that is the fault of this request only. Its file, if there is one, is set aside
    /// (kept), the fault is logged with the file's name, and the requester is told that the result cannot be judged, from
    /// memory, without another file. The other requests and the owner go on.
    async fn settle_unkept(
        &mut self,
        task_dir: &Path,
        mut pending: Pending,
        error: &PendingError,
    ) -> Result<(), OwnerError> {
        let path = pending_path(task_dir, pending.request);
        let kept_as = match set_aside(&path).await {
            Ok(aside) => Some(aside),
            Err(PendingError::Write { source, .. }) if source.kind() == std::io::ErrorKind::NotFound => None,
            Err(failure) => {
                tracing::warn!(
                    event = LogEvent::WorkerRequestDamaged.as_str(),
                    file = ?path,
                    error = %error_chain(&failure),
                    "the file of a worker's request cannot be set aside"
                );
                None
            }
        };
        tracing::warn!(
            event = LogEvent::WorkerRequestDamaged.as_str(),
            team = %pending.team,
            task = %pending.worker_task,
            file = ?path,
            kept_as = ?kept_as,
            request = %pending.request,
            error = %error_chain(error),
            "a stage of a worker's request cannot be kept: the request is settled as a wrong result"
        );
        let step = match &pending.stage {
            Stage::Ended => None,
            Stage::Checked(checked) | Stage::Settled { checked, .. } => checked.step,
        };
        let checked = Checked {
            step,
            files: Vec::new(),
            head: None,
            committed: false,
            outside: Vec::new(),
            found: None,
        };
        let settlement = Settlement::Returned {
            reasons: vec![format!(
                "the harness cannot keep its record of the worker's result in {} ({}), so what the worker did cannot be judged",
                path.file_name()
                    .map_or_else(String::new, |name| name.to_string_lossy().into_owned()),
                error_chain(error)
            )],
        };
        pending.stage = Stage::Settled {
            checked: Box::new(checked.clone()),
            settlement: settlement.clone(),
        };
        self.log_request_end(
            EndedRequest::from(&pending),
            checked.step.map(|step| step.to_string()),
            EndOutcome::Settled(&settlement),
        )
        .await;
        if self.answer_requester(&pending, &checked, &settlement).await? {
            self.answered_requests.insert(pending.request);
        }
        Ok(())
    }

    /// Whether the bus still has the request of `pending` running for its worker's task. A request that was answered, or is
    /// another worker's, is not settled from its file; one the bus cannot be asked about now is taken as running, and the
    /// bus is asked again at the next stage.
    async fn still_the_workers(&self, pending: &Pending) -> Result<bool, OwnerError> {
        if !self.owns_observed_result(pending).await? {
            tracing::warn!(event = "worker_result_dropped", request = %pending.request, worker = %pending.worker, "pending result no longer owns the observed execution");
            return Ok(false);
        }
        Ok(match self.parts.bus.helper_get(pending.request).await {
            Ok(known) if is_running_for(&known, &pending.worker_task, &pending.worker) => true,
            Ok(known) => {
                tracing::warn!(
                    event = LogEvent::WorkerRequestDamaged.as_str(),
                    request = %pending.request,
                    status = ?known.status,
                    "the bus does not have a request running for the worker whose file holds its result: the file is dropped"
                );
                false
            }
            // At the stage `Ended` the stage that reads the request drops its file; a result already checked is not brought
            // over for a request the bus forgot.
            Err(error) if error.class() == Some(FailureClass::NotFound) => matches!(pending.stage, Stage::Ended),
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::BusDown.as_str(),
                    request = %pending.request,
                    error = %error_chain(&error),
                    "the state of a request cannot be read now: its result is settled as if it still ran"
                );
                true
            }
        })
    }

    /// Removes the file of `request` from `task_dir`, and says once, if it cannot, so that a look does not repeat it.
    fn drop_pending_once(&mut self, task_dir: &Path, request: RequestId) {
        let path = pending_path(task_dir, request);
        // The try belongs to the file of the worker that is answered, not to the one the request goes from.
        if !self.again.contains_key(&request) {
            Self::drop_try(task_dir, request);
        }
        if let Err(error) = std::fs::remove_file(&path)
            && error.kind() != std::io::ErrorKind::NotFound
            && self.unreadable_requests.insert(format!("remove {}", path.display()))
        {
            tracing::warn!(
                event = LogEvent::WorkerRequestDamaged.as_str(),
                path = ?path,
                error = %error,
                "the file of a settled request cannot be removed"
            );
        }
    }

    /// Removes the file of `request` from `task_dir`; a file that is not there is the end the request wants.
    fn drop_pending(task_dir: &Path, request: RequestId) {
        let path = pending_path(task_dir, request);
        if let Err(error) = std::fs::remove_file(&path)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(
                event = LogEvent::WorkerRequestDamaged.as_str(),
                path = ?path,
                error = %error,
                "the file of a settled request cannot be removed"
            );
        }
    }

    /// Reads what the request asks and what the worker left, before the check: a result that is wrong already is told so.
    async fn gather_request(&self, pending: &Pending, workspace: Option<&RequestWorkspace>) -> Gathered {
        let work = match self.parts.bus.helper_work(pending.request).await {
            Ok(work) => work,
            Err(error) if error.class() == Some(FailureClass::NotFound) => return Gathered::Gone,
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::BusDown.as_str(),
                    request = %pending.request,
                    error = %error_chain(&error),
                    "what a request asks cannot be read now: it is tried again at the next look"
                );
                return Gathered::Later;
            }
        };
        let files: Vec<String> = work.files.iter().map(|path| path.as_str().to_owned()).collect();
        let mut checked = Checked {
            step: work.step,
            files,
            head: None,
            committed: false,
            outside: Vec::new(),
            found: None,
        };
        // The check rules belong to the repository the request works for: its rules file holds its own ones.
        let config = self.repo_config_of(&pending.team).plan();
        let reads_commit = work.check.as_deref().is_some_and(|text| match Check::from_str(text) {
            Ok(check) => request_check_needs_checkout(&check, config.check_seconds(), config.check_refuse()),
            // Parsing failures are reported by run_request_check; they cannot require reading a commit.
            Err(_) => false,
        });
        // File results always validate Git, even when their check executes nothing. Facts-only checks capture HEAD
        // only if they actually read the committed tree.
        if checked.step.is_some() && (scope_of(&checked.files) == Scope::Files || reads_commit) {
            match self.what_the_worker_left(pending, &work.files, workspace).await {
                Ok((head, committed, outside)) => {
                    checked.head = Some(head);
                    checked.committed = committed;
                    checked.outside = outside;
                }
                Err(reasons) => return Gathered::Wrong(checked, reasons),
            }
        }
        match (work.check, work.step) {
            (Some(text), Some(step)) => Gathered::Check(checked, step, text),
            _ => Gathered::Checked(checked),
        }
    }

    /// What the worker's worktree holds: its commit, whether it committed since the request was given to it, the files its
    /// commits changed outside `allowed`; or why that cannot be established, or the worker left changes uncommitted. The
    /// worktree and the commit the worker started from are the workspace's when the request was served in one. A request
    /// without named files only captures the current commit; it neither needs a new commit nor brings changes over.
    async fn what_the_worker_left(
        &self,
        pending: &Pending,
        allowed: &[agent_core::repo_path::RepoPath],
        workspace: Option<&RequestWorkspace>,
    ) -> Result<(String, bool, Vec<String>), Vec<String>> {
        let fail = |reason: String| vec![reason];
        let git = if let Some(record) = workspace {
            let worktree = request_workspace::worktree_of(
                self.parts.store.home(),
                &record.record().requester_repo,
                &record.record().worker_task,
            )
            .map_err(|error| {
                fail(format!(
                    "the worker's worktree cannot be reached: {}",
                    error_chain(&error)
                ))
            })?;
            self.task_git_for(&record.record().worker_task, &worktree, &pending.worker)
        } else {
            let Some(git) = self.git_of(&pending.team, &pending.worker_task, &pending.worker) else {
                return Err(fail("the worker's worktree cannot be reached".to_owned()));
            };
            git
        };
        let head = git
            .rev_parse(&Revision::Head)
            .await
            .map_err(|error| fail(format!("the worker's commit cannot be read: {}", error_chain(&error))))?;
        if allowed.is_empty() {
            return Ok((head.to_string(), false, Vec::new()));
        }
        // The commit the worker started from: the pending's base, or the workspace's base when the pending carries none.
        let base = pending
            .base
            .as_deref()
            .and_then(|base| CommitId::from_str(base).ok())
            .or_else(|| workspace.map(|record| record.record().base.clone()))
            .ok_or_else(|| {
                fail("the commit the worker started from is not known, so what it changed cannot be told".to_owned())
            })?;
        let committed = head != base;
        let mut outside = Vec::new();
        if committed {
            let changed = git.changed_between(&base, &head).await.map_err(|error| {
                fail(format!(
                    "the files the worker changed cannot be listed: {}",
                    error_chain(&error)
                ))
            })?;
            outside = changed
                .into_iter()
                .filter(|path| !allowed.contains(path))
                .map(|path| path.as_str().to_owned())
                .collect();
        }
        let uncommitted = git.uncommitted_files().await.map_err(|error| {
            fail(format!(
                "the files the worker left cannot be listed: {}",
                error_chain(&error)
            ))
        })?;
        // Only what the request names matters: a file the request did not name is never brought over, so leaving it is
        // harmless, and the files the harness itself keeps in a worktree are not the worker's work.
        let left: Vec<&agent_core::repo_path::RepoPath> = uncommitted
            .iter()
            .filter(|path| {
                allowed.iter().any(|named| {
                    path.as_str() == named.as_str()
                        || path
                            .as_str()
                            .strip_prefix(named.as_str())
                            .is_some_and(|rest| rest.starts_with('/'))
                })
            })
            .collect();
        if !left.is_empty() {
            let names: Vec<&str> = left.iter().map(|path| path.as_str()).collect();
            return Err(fail(format!(
                "the worker left files uncommitted that a commit does not hold: {}",
                names.join(", ")
            )));
        }
        Ok((head.to_string(), committed, outside))
    }

    /// Starts the check `text` of the request in the background, so that the owner goes on while it runs. The check runs
    /// from the workspace repository when served there, and from the worker's repository otherwise.
    fn start_request_check(
        &mut self,
        task_dir: &Path,
        pending: Pending,
        checked: Checked,
        step: ItemId,
        text: String,
        workspace: Option<&RequestWorkspace>,
    ) {
        let config = &self.parts.settings.config;
        let worktree = match workspace {
            Some(record) => request_workspace::worktree_of(
                self.parts.store.home(),
                &record.record().requester_repo,
                &record.record().worker_task,
            )
            .map(|worktree| worktree.as_path().to_path_buf())
            .map_err(|error| error_chain(&error)),
            None => self
                .worker_worktree(&pending.team, &pending.worker_task)
                .ok_or_else(|| "the worker's worktree cannot be reached".to_owned()),
        };
        let verification = (|| {
            let settings = CheckoutSettings::new(
                *config.verify(),
                &self.test_lock_file,
                self.parts.store.home().absolute_root(),
            )
            .map_err(|source| RequestVerificationError::Settings { source })?;
            let head = checked.head.as_deref().ok_or(RequestVerificationError::MissingHead)?;
            let head = CommitId::from_str(head).map_err(|source| RequestVerificationError::InvalidHead { source })?;
            Ok(RequestVerification {
                settings,
                agent_binary_dir: self.parts.engine.agent_binary_dir().clone(),
                task: pending.worker_task.clone(),
                warm_task: pending.requester_task.clone(),
                head,
            })
        })();
        // The bounds of the check belong to the repository the request works for: its rules file holds its own ones.
        let (check_seconds, check_refuse) = {
            let plan = self.repo_config_of(&pending.team).plan();
            (plan.check_seconds(), plan.check_refuse().to_vec())
        };
        let mut job = RequestCheck::new(worktree, task_dir.to_owned(), step, text, check_seconds, check_refuse);
        job.verification = verification;
        job.task_git = Some(self.task_git.clone());
        let settings = std::sync::Arc::clone(&self.parts.settings);
        let home = self.parts.store.home().clone();
        let agent_binary_dir = self.parts.engine.agent_binary_dir().clone();
        let identity = agent_runtime::git::CommitIdentity::for_agent(config.git(), &pending.worker);
        let abort = self.request_checks.spawn(async move {
            // Worker checks are agent commands too: remove inherited write credentials before
            // applying the same access policy as runs and ordinary plan checks.
            job.environment = agent_runtime::run::check_environment_with_access(
                &settings.secrets,
                &agent_binary_dir,
                &settings.config.binaries().agent_path,
                agent_runtime::run::EnvironmentLocation {
                    home: home.root(),
                    task_dir: &job.task_dir,
                    access: settings.config.github().agent_access,
                },
                &identity,
            )
            .await;
            run_request_check(job).await
        });
        self.request_checking.insert(
            abort.id(),
            Checking {
                task_dir: task_dir.to_owned(),
                pending,
                checked,
            },
        );
    }

    /// Takes the end of a check that ran in the background: the request goes on from the stage `Checked`.
    ///
    /// # Errors
    /// [`OwnerError`] when the clock or the state fails.
    pub(super) async fn request_check_done(
        &mut self,
        joined: Result<(tokio::task::Id, Found), tokio::task::JoinError>,
    ) -> Result<(), OwnerError> {
        let (id, found) = match joined {
            Ok(done) => done,
            Err(error) => (
                error.id(),
                Found {
                    outcome: CheckOutcome::Failed,
                    line: String::new(),
                    tail: String::new(),
                    reason: Some(format!("the check could not run: {error}")),
                    duration_ms: 0,
                    output: None,
                },
            ),
        };
        let Some(checking) = self.request_checking.remove(&id) else {
            return Ok(());
        };
        let Checking {
            task_dir,
            mut pending,
            mut checked,
        } = checking;
        let worker_task = pending.worker_task.clone();
        let passed = found.outcome == CheckOutcome::Passed;
        self.checkpoints.note_check(&worker_task, passed, &found.line);
        checked.found = Some(found);
        let team = pending.team.clone();
        pending.stage = Stage::Checked(Box::new(checked));
        if let Err(error) = write_pending(&task_dir, &pending) {
            return self.settle_unkept(&task_dir, pending, &error).await;
        }
        self.job_checkpoint(&worker_task, agent_core::history::CheckpointCause::RequestChecked)
            .await;
        self.look_at(&team);
        Ok(())
    }

    /// Decides what the checked result is worth and, when it is good, brings the worker's commit over; a wrong one goes once
    /// more to another worker, or, the second time, back to the requester.
    async fn settle_result(
        &self,
        pending: &Pending,
        checked: &Checked,
        workspace: Option<&RequestWorkspace>,
    ) -> Settlement {
        let journal = match self.owned_journal(&pending.requester_task, pending.request).await {
            Ok(journal) => journal,
            Err(error) => {
                return Settlement::Returned {
                    reasons: vec![format!("cannot read execution ownership: {}", error_chain(&error))],
                };
            }
        };
        let ending = journal
            .as_ref()
            .and_then(agent_runtime::worker_request::recovery::Journal::ending)
            .unwrap_or(WorkerEnding::Done);
        if ending == WorkerEnding::Done
            && (checked.step.is_none() || (checked.files.is_empty() && checked.found.is_none()))
        {
            return Settlement::Report;
        }
        // The bound belongs to the repository the request works for: its rules file holds its own limits.
        let workers = self.worker_settings_of(&pending.team);
        let limit = workers.seconds();
        let mut facts = facts_of(checked, pending.run_seconds, limit);
        let stopped_past = stopped_past_seconds(ending, pending.run_seconds, limit);
        facts.past_seconds |= stopped_past;
        let tried = self.try_of(pending);
        facts.ending = ending;
        facts.try_number = tried.number;
        facts.tries = workers.tries();
        facts.elsewhere = if ending == WorkerEnding::NoStatus && !stopped_past {
            Elsewhere::None
        } else {
            self.elsewhere_of(pending).await
        };
        match decide(&facts) {
            Verdict::Accept if facts.scope == Scope::Facts => Settlement::Report,
            // The worker ended DONE, the request's check passed and no named file was left uncommitted (that is refused
            // earlier, while the result is gathered): a job that only reads or runs commands has nothing to bring over,
            // and its answer is the report.
            Verdict::Accept if !checked.committed => Settlement::Report,
            Verdict::Accept => self.bring_over(pending, checked, workspace).await,
            Verdict::GiveToAnother { wrong } => {
                self.wrong_settlement(pending, reasons_of(checked, &wrong, limit), true)
            }
            Verdict::Return { wrong } => self.wrong_settlement(pending, reasons_of(checked, &wrong, limit), false),
        }
    }

    /// Brings what the worker committed since the request was given to it to the requester's branch, once: a commit that is
    /// there already is not brought again. The commit the worker started from is the workspace's base when the pending
    /// carries none.
    async fn bring_over(
        &self,
        pending: &Pending,
        checked: &Checked,
        workspace: Option<&RequestWorkspace>,
    ) -> Settlement {
        let returned = |reason: String| Settlement::Returned { reasons: vec![reason] };
        let Some(head) = checked.head.as_deref().and_then(|head| CommitId::from_str(head).ok()) else {
            return returned("the worker's commit cannot be read".to_owned());
        };
        let Some(base) = pending
            .base
            .as_deref()
            .and_then(|base| CommitId::from_str(base).ok())
            .or_else(|| workspace.map(|record| record.record().base.clone()))
        else {
            return returned("the commit the worker started from is not known".to_owned());
        };
        let Some(git) = self.git_of(&pending.team, &pending.requester_task, &pending.requester) else {
            return returned("the requester's worktree cannot be reached".to_owned());
        };
        match git.brought_over(&head).await {
            Ok(Some(commit)) => {
                return Settlement::Brought {
                    commit: commit.to_string(),
                };
            }
            Ok(None) => {}
            Err(error) => {
                return returned(format!(
                    "the requester's branch cannot be read: {}",
                    error_chain(&error)
                ));
            }
        }
        let Some(round) = self.requester_round(&pending.team, &pending.requester_task) else {
            return returned("the requester has no round to keep a snapshot of its worktree under".to_owned());
        };
        let Some(worktree) = self.worktree_of_task(&pending.team, &pending.requester_task) else {
            return returned("the requester's worktree is not there to keep a snapshot of".to_owned());
        };
        match git
            .bring_over_since_with_snapshot(&base, &head, &round, &pending.requester_task)
            .await
        {
            Ok(BringOver::Applied { snapshot, commit }) => {
                self.note_snapshot(&worktree, &round, &pending.requester_task, snapshot)
                    .await;
                Settlement::Brought {
                    commit: commit.to_string(),
                }
            }
            Ok(BringOver::Conflicted { snapshot, files, .. } | BringOver::InTheWay { snapshot, files, .. }) => {
                self.note_snapshot(&worktree, &round, &pending.requester_task, snapshot)
                    .await;
                Settlement::Conflict {
                    files: files.iter().map(|path| path.as_str().to_owned()).collect(),
                }
            }
            Err(failure) => {
                // The snapshot was taken before the merge failed: it is kept and pruned like the others.
                if let Some(snapshot) = failure.snapshot {
                    self.note_snapshot(&worktree, &round, &pending.requester_task, snapshot)
                        .await;
                }
                returned(format!(
                    "the commit cannot be brought over: {}",
                    error_chain(&failure.source)
                ))
            }
        }
    }

    /// Answers the bus and tells the requester for a settled request; `true` when both are done, `false` when the bus
    /// cannot take them now and they are tried again at the next look.
    async fn answer_requester(
        &mut self,
        pending: &Pending,
        checked: &Checked,
        settlement: &Settlement,
    ) -> Result<bool, OwnerError> {
        let (status, summary, notice) = match self.words_of(pending, checked, settlement) {
            Ok(words) => words,
            Err(error) => {
                // The catalog's texts are checked by a test: this is a bug, and the requester is told what it can be told.
                tracing::warn!(
                    event = LogEvent::WorkerRequestDamaged.as_str(),
                    error = %error_chain(&error),
                    "the answer to a request cannot be worded"
                );
                let text = format!(
                    "Your request H{} to the workers is answered, but the harness could not word the answer. The worker's report:\n\n{}",
                    pending.request.number(),
                    pending.summary
                );
                (
                    DelegationStatus::Failed,
                    text.clone(),
                    BusNotice::HelperFailed {
                        request: pending.request,
                        worker: pending.worker.clone(),
                        reason: text,
                    },
                )
            }
        };
        // What the next requests' choice of a worker remembers of this one: a conflict with the requester's branch is not
        // the worker's failure.
        match settlement {
            Settlement::Report | Settlement::Brought { .. } => self.pool_dispatch.turns.succeeded(&pending.worker),
            Settlement::Returned { .. } | Settlement::ReturnedAfterTries { .. } | Settlement::Again { .. } => {
                self.pool_dispatch.turns.failed(&pending.worker);
            }
            Settlement::Conflict { .. } => {}
        }
        if let Some(outcome) = self.settle_owned_request(pending, status, &summary, &notice).await? {
            if matches!(outcome, OwnedOutcome::Applied | OwnedOutcome::Replay) {
                self.checklist_answered(pending, settlement);
                // The bus put the notice on the requester's session itself: a waiting solo task is woken to read it.
                self.note_message_to(&pending.requester_task);
                self.rate_by_harness(pending, settlement, checked.step).await;
                if let (Settlement::Brought { commit }, Some(step)) = (settlement, checked.step) {
                    self.record_confirmed(pending, checked, step, commit).await?;
                }
            }
            return Ok(true);
        }
        tracing::info!(
            event = LogEvent::RequestDelegated.as_str(),
            request = %pending.request,
            worker = %pending.worker,
            requester = %pending.requester,
            step = ?checked.step.map(|step| step.to_string()),
            outcome = settlement.outcome(),
            run_seconds = pending.run_seconds,
            "the result of a worker is settled"
        );
        let jobs = [
            BusJob::Answer {
                request: pending.request,
                update: DelegationUpdate {
                    status: Some(status),
                    task: None,
                    summary: Some(summary),
                },
            },
            BusJob::Tell {
                to: pending.requester.clone(),
                notice,
            },
        ];
        match self.carry_answer_jobs(pending, jobs).await? {
            AnswerJobs::Retry => return Ok(false),
            AnswerJobs::Carried => {
                self.checklist_answered(pending, settlement);
                self.rate_by_harness(pending, settlement, checked.step).await;
            }
            AnswerJobs::Dropped => {}
        }
        if let (Settlement::Brought { commit }, Some(step)) = (settlement, checked.step) {
            self.record_confirmed(pending, checked, step, commit).await?;
        }
        Ok(true)
    }

    /// Carries out the jobs that answer a request, in order, and says how they went. A job the bus refuses for good is
    /// dropped and the rest still run; a transient failure stops the jobs, so that the answer is tried again later.
    async fn carry_answer_jobs(&mut self, pending: &Pending, jobs: [BusJob; 2]) -> Result<AnswerJobs, OwnerError> {
        let mut outcome = AnswerJobs::Carried;
        for job in jobs {
            let outbound = Outbound {
                team: pending.team.clone(),
                job,
            };
            match self.carry_out(&outbound).await? {
                Ok(()) => self.note_carried(&outbound),
                // What the bus refuses for good would be asked for ever: it is told and let go.
                Err(error) if !is_transient(&error) => {
                    outcome = AnswerJobs::Dropped;
                    tracing::warn!(
                        event = LogEvent::BusDown.as_str(),
                        request = %pending.request,
                        error = %error_chain(&error),
                        "the bus refuses the answer to a request for good: it is dropped"
                    );
                }
                Err(error) => {
                    tracing::warn!(
                        event = LogEvent::BusDown.as_str(),
                        request = %pending.request,
                        error = %error_chain(&error),
                        "the bus does not answer: the answer to a request is tried again at the next look"
                    );
                    return Ok(AnswerJobs::Retry);
                }
            }
        }
        Ok(outcome)
    }

    /// The status, the summary and the notice of the answer.
    fn words_of(
        &self,
        pending: &Pending,
        checked: &Checked,
        settlement: &Settlement,
    ) -> Result<(DelegationStatus, String, BusNotice), NoticeRenderError> {
        let texts: &TeamPrompts = &self.parts.team_texts;
        let step = checked.step.map_or_else(String::new, |step| step.to_string());
        let tail = checked
            .found
            .as_ref()
            .map(|found| found.tail.trim().to_owned())
            .filter(|tail| !tail.is_empty())
            .unwrap_or_else(|| NO_OUTPUT.to_owned());
        let files = checked.files.join(", ");
        let (status, text) = match settlement {
            Settlement::Report => (DelegationStatus::Done, self.report_words(pending)?),
            Settlement::Brought { commit } => (
                DelegationStatus::Done,
                crate::daemon::team::worker_result_brought(texts, &pending.worker, &step, commit, &files, &tail)?,
            ),
            Settlement::Conflict { files } => (
                DelegationStatus::Failed,
                crate::daemon::team::worker_result_conflict(
                    texts,
                    &pending.worker,
                    &step,
                    checked.head.as_deref().unwrap_or_default(),
                    &files.join(", "),
                )?,
            ),
            Settlement::ReturnedAfterTries { reasons } => (
                DelegationStatus::Failed,
                crate::daemon::team::worker_step_returned(
                    texts,
                    pending.request,
                    &step,
                    reasons,
                    crate::daemon::team::StepResults::EveryTry,
                )?,
            ),
            Settlement::Returned { reasons } | Settlement::Again { reasons } => (
                DelegationStatus::Failed,
                crate::daemon::team::worker_step_returned(
                    texts,
                    pending.request,
                    &step,
                    reasons,
                    crate::daemon::team::StepResults::One,
                )?,
            ),
        };
        let notice = match status {
            DelegationStatus::Done => BusNotice::HelperResult {
                request: pending.request,
                worker: pending.worker.clone(),
                summary: text.clone(),
            },
            _ => BusNotice::HelperFailed {
                request: pending.request,
                worker: pending.worker.clone(),
                reason: text.clone(),
            },
        };
        Ok((status, text, notice))
    }

    /// Rates the result of a step the harness asked for `used`, when the result is used (see [`harness_rating_note`]).
    /// A rating that fails is logged and left as it is: the holder's next step then waits for a rating as before. A rating
    /// the holder gave first is kept by the bus and is not logged.
    async fn rate_by_harness(&self, pending: &Pending, settlement: &Settlement, step: Option<ItemId>) {
        let Some(note) = harness_rating_note(settlement, step) else {
            return;
        };
        match self
            .parts
            .bus
            .helper_rate(pending.request, HelperVerdict::Used, note)
            .await
        {
            Ok(HelperRated::Rated) => {
                tracing::info!(
                    event = LogEvent::WorkerResultRated.as_str(),
                    task = %pending.requester_task,
                    request = %pending.request,
                    "the harness rated the worker result it brought in"
                );
            }
            Ok(HelperRated::Kept) => {}
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::BusDown.as_str(),
                    request = %pending.request,
                    error = %error_chain(&error),
                    "the harness could not rate the result of a worker's step: the holder's next step waits for a rating"
                );
            }
        }
    }

    /// Records in the history that the check of step `step` of the requester's plan passed on the worker's commit.
    async fn record_confirmed(
        &mut self,
        pending: &Pending,
        checked: &Checked,
        step: ItemId,
        commit: &str,
    ) -> Result<(), OwnerError> {
        let at = Timestamp::now(&self.parts.clock)?;
        let record = agent_runtime::history::JudgementRecord {
            task: pending.requester_task.clone(),
            team: pending.team.clone(),
            run: None,
            at,
            step,
            state: JudgementState::Confirmed,
            check: checked.found.as_ref().map(|found| found.line.clone()),
            reason: Some(format!(
                "done by the worker {} (H{}), commit {commit}",
                pending.worker,
                pending.request.number()
            )),
            duration_ms: checked.found.as_ref().map_or(0, |found| found.duration_ms),
            output_path: checked.found.as_ref().and_then(|found| found.output.clone()),
        };
        self.record_judgements(&pending.requester_task, vec![record])
            .await
            .map(drop)
    }
}

/// The note of the rating the harness gives a result it asked for, when that result is used: brought in or passed on
/// as a report. A brought result without a step of a plan, or one that is not used, gets no rating from the harness;
/// a report without a step is the triage of a failed gate and is rated.
#[must_use]
fn harness_rating_note(settlement: &Settlement, step: Option<ItemId>) -> Option<&'static str> {
    match settlement {
        Settlement::Brought { .. } => {
            step?;
            Some("rated by the harness: its check passed and its commit was brought in")
        }
        Settlement::Report => Some(match step {
            Some(_) => "rated by the harness: its check passed and its report was passed on",
            None => "rated by the harness: its report was passed on",
        }),
        Settlement::Conflict { .. }
        | Settlement::Again { .. }
        | Settlement::Returned { .. }
        | Settlement::ReturnedAfterTries { .. } => None,
    }
}

/// The reason a request whose file cannot be used is returned with: the file, why, and where it is kept.
fn damage_reason(path: &Path, aside: &Path, error: &PendingError) -> String {
    let name = |path: &Path| {
        path.file_name()
            .map_or_else(String::new, |name| name.to_string_lossy().into_owned())
    };
    format!(
        "the harness's record of the worker's result, {}, cannot be used ({}); it is kept as {}, and what the worker did cannot \
         be judged",
        name(path),
        error_chain(error),
        name(aside)
    )
}

/// The file of a request that is settled as returned, with `reason`, for the request `known` to the bus, given to the worker
/// of `who` (team, worker task, worker).
fn returned_for_damage(
    who: (&TeamId, &TaskId, &AgentName),
    (request, known): (RequestId, &DelegationRequest),
    step: Option<ItemId>,
    reason: String,
) -> Pending {
    Pending {
        request,
        team: who.0.clone(),
        requester: known.from.clone(),
        requester_task: known.from_task.clone(),
        worker: who.2.clone(),
        worker_task: who.1.clone(),
        summary: known.summary.clone(),
        run_seconds: 0,
        base: None,
        stage: Stage::Settled {
            checked: Box::new(Checked {
                step,
                files: Vec::new(),
                head: None,
                committed: false,
                outside: Vec::new(),
                found: None,
            }),
            settlement: Settlement::Returned { reasons: vec![reason] },
        },
    }
}

/// Whether the bus has the request `known` still in the hands of the worker whose task is `worker_task`: only such a request
/// is settled from a file; one that is answered, queued or another worker's is not the file's to settle.
fn is_running_for(known: &DelegationRequest, worker_task: &TaskId, worker: &AgentName) -> bool {
    // The bus names the worker at once, when the request is handed out, and the task only with the update that follows: until
    // that lands the task may still be the earlier worker's. Whatever the bus names must be this worker; it must name one.
    let hers = (known.helper_task.is_some() || known.worker.is_some())
        && known.worker.as_ref().is_none_or(|name| name == worker)
        && known.helper_task.as_ref().is_none_or(|task| task == worker_task);
    matches!(known.status, DelegationStatus::Running | DelegationStatus::Starting) && hers
}

/// The captured commit and daemon policy a worker check must judge.
#[derive(Debug)]
struct RequestVerification {
    /// Verification policy, home and machine test lock captured before the check starts.
    settings: CheckoutSettings,
    /// The daemon-resolved directory containing the sandbox wrapper.
    agent_binary_dir: AbsolutePath,
    /// The worker whose verification directory owns this check.
    task: TaskId,
    /// The requesting member's task, whose warm build directory the check borrows.
    warm_task: TaskId,
    /// The commit captured when the worker result was read, never a later HEAD.
    head: CommitId,
}

/// Why the captured inputs of a worker check cannot be prepared.
#[derive(Debug, thiserror::Error)]
enum RequestVerificationError {
    /// The daemon's verification settings contain an unusable path.
    #[error("cannot prepare the worker check's verification settings")]
    Settings {
        /// The invalid setting and its cause.
        #[source]
        source: JudgedCheckoutError,
    },
    /// The worker result did not capture a commit.
    #[error("the worker left no commit to judge")]
    MissingHead,
    /// The captured commit is not a valid Git object ID.
    #[error("the worker's captured commit is invalid")]
    InvalidHead {
        /// The rejected object ID.
        #[source]
        source: InvalidCommitId,
    },
}

/// Whether this check reads or runs anything in the judged commit.
fn request_check_needs_checkout(check: &Check, seconds: u64, refuse: &[String]) -> bool {
    matches!(check, Check::Exists(_)) || matches!(check_run(Some(check), seconds, refuse), CheckRun::Run(_))
}

/// What a check in the background needs: it runs without the owner.
#[derive(Debug)]
struct RequestCheck {
    /// Agent credentials and inherited removals, or the cause that prevents running the check.
    environment: Result<agent_runtime::run::AgentEnvironment, agent_runtime::run::RunError>,
    /// The verification inputs, or the cause retained in the failed result.
    verification: Result<RequestVerification, RequestVerificationError>,
    /// Shared daemon Git boundary factory; falls back to one rooted at the settings home when omitted in unit tests.
    task_git: Option<agent_runtime::git::task::TaskGit>,
    /// The worker's worktree, or the cause retained in the failed check result.
    worktree: Result<PathBuf, String>,
    /// The worker's task directory, where the output is kept.
    task_dir: PathBuf,
    /// The step of the requester's plan the request is for.
    step: ItemId,
    /// The check, as the request has it.
    text: String,
    /// `[plan] check_seconds`.
    seconds: u64,
    /// `[plan] check_refuse`.
    refuse: Vec<String>,
}

impl RequestCheck {
    /// Keeps either the resolved worktree or its cause for the recorded check result.
    fn new(
        worktree: Result<PathBuf, String>,
        task_dir: PathBuf,
        step: ItemId,
        text: String,
        seconds: u64,
        refuse: Vec<String>,
    ) -> Self {
        Self {
            environment: Ok(agent_runtime::run::AgentEnvironment {
                env: std::collections::BTreeMap::new(),
                remove: Vec::new(),
            }),
            verification: Err(RequestVerificationError::MissingHead),
            task_git: None,
            worktree,
            task_dir,
            step,
            text,
            seconds,
            refuse,
        }
    }
}

/// Runs a request check in a disposable checkout of the worker's captured commit.
async fn run_request_check(job: RequestCheck) -> Found {
    let failed = |reason: String| Found {
        outcome: CheckOutcome::Failed,
        line: job.text.clone(),
        tail: String::new(),
        reason: Some(reason),
        duration_ms: 0,
        output: None,
    };
    let Ok(check) = Check::from_str(&job.text) else {
        return failed("the check is not one the harness can run".to_owned());
    };
    let environment = match job.environment {
        Ok(environment) => environment,
        Err(error) => return failed(error_chain(&error)),
    };
    let envs: Vec<_> = environment
        .env
        .into_iter()
        .map(|(name, value)| (name.as_str().to_owned(), value))
        .collect();
    let checkout = if request_check_needs_checkout(&check, job.seconds, &job.refuse) {
        let worktree = match &job.worktree {
            Ok(path) => path,
            Err(reason) => return failed(reason.clone()),
        };
        let verification = match &job.verification {
            Ok(verification) => verification,
            Err(error) => return failed(error_chain(error)),
        };
        let abs_worktree = match worktree.to_str().map(AbsolutePath::from_str) {
            Some(Ok(path)) => path,
            Some(Err(error)) => return failed(error_chain(&error)),
            None => return failed(format!("path is not UTF-8: {}", worktree.display())),
        };
        let home = verification.settings.home();
        let task_git = job
            .task_git
            .clone()
            .unwrap_or_else(|| agent_runtime::git::task::TaskGit::new(home.clone()));
        let source_git = task_git.git(&verification.task, &abs_worktree, verification_identity());
        match checkout_of_commit_with_git(
            &verification.settings,
            &verification.task,
            &verification.warm_task,
            worktree,
            source_git,
            &home,
            &verification.head,
        )
        .await
        {
            Ok(checkout) => Some((checkout, &verification.agent_binary_dir)),
            Err(error) => return failed(error_chain(&error)),
        }
    } else {
        None
    };
    let context = CheckContext {
        remove: &environment.remove,
        worktree: checkout
            .as_ref()
            .map_or(job.task_dir.as_path(), |(checkout, _)| checkout.checkout().as_path()),
        task_dir: &job.task_dir,
        run: None,
        check_seconds: job.seconds,
        check_refuse: &job.refuse,
        envs: &envs,
    };
    let result = match &checkout {
        Some((checkout, agent_binary_dir)) => {
            execute_verified_request_check(&context, checkout, agent_binary_dir, &job.step, &check).await
        }
        None => execute_request_check(&context, &job.step, &check).await,
    };
    if let Some((checkout, _)) = checkout {
        close_checkout(checkout).await;
    }
    match result {
        Ok(result) => {
            let tail = request_check_tail(&job.task_dir, &result).await;
            Found {
                outcome: request_check_outcome(&result),
                line: result.check_line.clone().unwrap_or_else(|| job.text.clone()),
                tail,
                reason: result.reason.clone(),
                duration_ms: result.duration_ms,
                output: result.output_path.clone(),
            }
        }
        Err(error) => failed(error_chain(&error)),
    }
}

/// Reads the check's recorded output without withholding its judgement if the log is unavailable.
async fn request_check_tail(task_dir: &Path, result: &JudgementResult) -> String {
    match &result.output_path {
        Some(path) => match read_check_tail(&task_dir.join(path)).await {
            Ok(tail) => tail,
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::WorkerRequestDamaged.as_str(),
                    path = ?path,
                    error = %error_chain(&error),
                    "the output of a request's check cannot be read: the requester is told without its end"
                );
                String::new()
            }
        },
        None => result.tail.clone(),
    }
}

#[cfg(test)]
pub(super) mod tests;

#[cfg(test)]
mod pause_tests;

/// Retains the actual rejection causes alongside a retry snapshot.
pub(super) fn rejection_causes(checked: &Checked, ending: WorkerEnding, seconds: u64, limit: u64) -> Vec<Wrong> {
    let mut facts = facts_of(checked, seconds, limit);
    facts.ending = ending;
    facts.past_seconds |= stopped_past_seconds(ending, seconds, limit);
    match decide(&facts) {
        Verdict::GiveToAnother { wrong } | Verdict::Return { wrong } => wrong,
        Verdict::Accept => vec![Wrong::NoCommit],
    }
}

/// How the jobs that answer a request went on the bus.
enum AnswerJobs {
    /// Every job was carried out: the answer and the notice reached the bus.
    Carried,
    /// A job was refused for good and dropped: the requester does not get all of its answer.
    Dropped,
    /// The bus did not answer: the jobs stop here and the answer is tried again at the next look.
    Retry,
}
