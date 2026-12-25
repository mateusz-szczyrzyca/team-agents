//! The owner runs the `kind = "agent"` checks of `[repo.stages]`: each missing one becomes a step-less pool request
//! whose worker judges the named checklist at the stage's commit, and its verdict is recorded as a stage check, so the
//! stage acts exactly as it does for a command check.
//!
//! The request is titled `Stage check <name> of <stage> at <short commit>`; the worker's checkout starts at the stage
//! commit and is thrown away, never merged. `PASS` records a pass, `FAIL: <reason>` a failure with exit code 1; anything
//! else — an unclear answer, a failed or timed-out run — goes once more to a worker of another provider, and a second
//! such end records a failure with exit code 2. A repository with no pool worker records the failure at once.

use std::collections::HashMap;
use std::num::{NonZeroI32, NonZeroU32};
use std::path::{Path, PathBuf};

use agent_core::config::{AbsolutePath, CheckName, Program, StageCheck, StageName};
use agent_core::decide::worker_result::WorkerEnding;
use agent_core::ids::{AgentName, TaskId, TeamId};
use agent_core::kinds::CliKind;
use agent_core::log::LogEvent;
use agent_core::prompt::{TeamPrompt, Variables};
use agent_core::stage_check_verdict::{self, StageCheckVerdict};
use agent_core::state::{CommitId, PrNumber, StageCheckRecord, StageCheckResult, Timestamp};
use agent_runtime::agentbus::{Delegation, DelegationStatus, DelegationUpdate, FailureClass, RequestId};
use agent_runtime::process::error_chain;
use agent_runtime::request_workspace::RequestWorkspace;
use agent_runtime::worker_request::{Checked, Pending, Settlement, Stage, Try};

use super::super::worker_result::Again;
use super::super::worker_steps::path_text;
use super::super::{Owner, OwnerError};
use super::Lead;
use crate::daemon::gate::RunAgain;

/// The exit code recorded for an agent stage check that failed: the worker answered `FAIL`.
const FAILED_EXIT: NonZeroI32 = NonZeroI32::new(1).unwrap();

/// The exit code recorded for an agent stage check that ended without a verdict.
const NO_VERDICT_EXIT: NonZeroI32 = NonZeroI32::new(2).unwrap();

/// How a pool worker's run of an agent stage check ended, before the check is settled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::daemon::owner) enum StageRunEnding {
    /// The worker ended `STATUS: DONE`: its report is parsed as the verdict.
    Done,
    /// The worker ran out of time.
    TimedOut,
    /// The worker ended without a usable report: a failure, a question, no status, a hang or a crash.
    Failed(String),
}

/// One agent stage check this daemon asked a pool worker for; cleared on a restart, so a missing check is asked again.
#[derive(Debug, Clone)]
pub(in crate::daemon::owner) struct StageAgentRequest {
    /// The team the check belongs to.
    pub(in crate::daemon::owner) team: TeamId,
    /// The task whose records keep the result.
    pub(in crate::daemon::owner) task: TaskId,
    /// The pull request the stage belongs to; none for an acceptance stage.
    pub(in crate::daemon::owner) pr: Option<PrNumber>,
    /// The stage the check belongs to.
    pub(in crate::daemon::owner) stage: StageName,
    /// The commit the worker judges.
    pub(in crate::daemon::owner) commit: CommitId,
    /// The check's name in its stage.
    pub(in crate::daemon::owner) check: CheckName,
    /// The repository checkout the worker's workspace is prepared from and released through.
    pub(in crate::daemon::owner) source: AbsolutePath,
    /// How the current worker's run ended, consumed during settlement.
    pub(in crate::daemon::owner) last_ending: Option<StageRunEnding>,
    /// The reports of earlier ends that did not come from a worker run, such as a request nobody took in time.
    pub(in crate::daemon::owner) earlier: Vec<String>,
}

/// What a pending result is before it is settled, as far as its bus request shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::daemon::owner) enum PendingIs {
    /// The request is an agent stage check.
    StageCheck,
    /// The request is an ordinary worker result.
    Ordinary,
    /// The bus cannot say what the request is now; the pending is left for the next look.
    Unknown,
}

/// The identity of one agent check execution for a task, stage, commit and check name.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(in crate::daemon::owner) struct StageAgentKey {
    /// The task whose records keep the result.
    pub(in crate::daemon::owner) task: TaskId,
    /// The stage the check belongs to.
    pub(in crate::daemon::owner) stage: StageName,
    /// The commit the worker judges.
    pub(in crate::daemon::owner) commit: CommitId,
    /// The check's name in its stage.
    pub(in crate::daemon::owner) check: CheckName,
}

/// The stage run an agent check belongs to: which pull request (when the stage has one), which stage and on which commit
/// it judges, and which outcomes of a record of an earlier run of the same run are rerun.
#[derive(Debug, Clone, Copy)]
pub(in crate::daemon::owner) struct StageRun<'a> {
    /// The pull request the stage belongs to; none for an acceptance stage.
    pub(in crate::daemon::owner) pr: Option<PrNumber>,
    /// The stage the check belongs to.
    pub(in crate::daemon::owner) stage: StageName,
    /// The commit the check judges.
    pub(in crate::daemon::owner) commit: &'a CommitId,
    /// Which records of an earlier run at this run are rerun.
    pub(in crate::daemon::owner) again: RunAgain,
}

impl<'a> StageRun<'a> {
    /// The run of `stage` at `commit` for `pr` that reruns the records `again` names.
    pub(in crate::daemon::owner) fn new(
        pr: Option<PrNumber>,
        stage: StageName,
        commit: &'a CommitId,
        again: RunAgain,
    ) -> Self {
        Self {
            pr,
            stage,
            commit,
            again,
        }
    }
}

/// The agent stage checks this daemon asked, by request and by check; empty after a restart.
#[derive(Debug, Default)]
pub(in crate::daemon::owner) struct State {
    /// The active requests, by bus request.
    pub(in crate::daemon::owner) by_request: HashMap<RequestId, StageAgentRequest>,
    /// The active requests by their check, so the same check is not asked twice.
    pub(in crate::daemon::owner) by_key: HashMap<StageAgentKey, RequestId>,
}

impl State {
    /// The request of the check `key`, when this daemon asked it and it is still out.
    pub(in crate::daemon::owner) fn request_of(&self, key: &StageAgentKey) -> Option<RequestId> {
        self.by_key.get(key).copied()
    }

    /// The commit the worker of `request` must check out: the stage's commit, when this daemon asked `request`.
    pub(in crate::daemon::owner) fn commit_of(&self, request: RequestId) -> Option<&CommitId> {
        self.by_request.get(&request).map(|meta| &meta.commit)
    }

    /// The repository checkout the worker's workspace of `request` is prepared from and released through.
    pub(in crate::daemon::owner) fn source_of(&self, request: RequestId) -> Option<&AbsolutePath> {
        self.by_request.get(&request).map(|meta| &meta.source)
    }

    /// Whether a check of `team` is still out with the pool; with `stage` given, only a check of that stage counts.
    /// A pending check keeps its team open and out of idle removal: the record it will write is still missing, and the
    /// after-merge stage runs once every round of the team is closed.
    pub(in crate::daemon::owner) fn has_pending(&self, team: &TeamId, stage: Option<StageName>) -> bool {
        self.by_request
            .values()
            .any(|meta| &meta.team == team && stage.is_none_or(|stage| meta.stage == stage))
    }

    /// Whether a check of `team`, `stage` and `commit` is still out with the pool, so an older record of the same
    /// check must not settle the stage while its rerun is in progress.
    pub(in crate::daemon::owner) fn has_pending_at(&self, team: &TeamId, stage: StageName, commit: &CommitId) -> bool {
        self.by_request
            .values()
            .any(|meta| &meta.team == team && meta.stage == stage && &meta.commit == commit)
    }

    /// Whether the agent check `check` of `team`, `stage` and `commit` is still out with the pool.
    pub(in crate::daemon::owner) fn has_pending_check(
        &self,
        team: &TeamId,
        stage: StageName,
        commit: &CommitId,
        check: &CheckName,
    ) -> bool {
        self.by_request
            .values()
            .any(|meta| &meta.team == team && meta.stage == stage && &meta.commit == commit && &meta.check == check)
    }

    /// Forgets the request `request`, if this daemon made it.
    fn forget(&mut self, request: RequestId) {
        if let Some(meta) = self.by_request.remove(&request) {
            self.by_key.remove(&StageAgentKey {
                task: meta.task,
                stage: meta.stage,
                commit: meta.commit,
                check: meta.check,
            });
        }
    }
}

/// The short form of `commit` used in the title of a request.
fn short_commit(commit: &CommitId) -> String {
    commit.as_str().chars().take(7).collect()
}

/// The title of the request for `check` of `stage` at `commit`, which is also its first line.
fn title_of(check: &CheckName, stage: StageName, commit: &CommitId) -> String {
    format!(
        "Stage check {} of {} at {}",
        check.as_str(),
        stage.as_str(),
        short_commit(commit)
    )
}

/// The report of one wrong try, as the log and the second worker read it.
fn attempt_report(worker: &agent_core::ids::AgentName, report: &str) -> String {
    format!("{worker} answered:\n{report}")
}

/// The report of a second wrong try: the reasons of every try, oldest first.
fn second_failure_report(earlier: &[String], report: &str) -> String {
    if earlier.is_empty() {
        return format!("{report}\n(no pool worker of another provider is available)\n");
    }
    let mut text = String::new();
    for earlier in earlier {
        text.push_str(earlier);
        text.push_str("\n--- second attempt ---\n");
    }
    text.push_str(report);
    text.push('\n');
    text
}

/// How a worker's run of an agent stage check ended, as the settlement judges it.
pub(in crate::daemon::owner) fn stage_ending_of(ending: WorkerEnding) -> StageRunEnding {
    match ending {
        WorkerEnding::Done => StageRunEnding::Done,
        WorkerEnding::Failed => StageRunEnding::Failed("the worker reported STATUS: FAILED".to_owned()),
        WorkerEnding::Cannot => StageRunEnding::Failed("the worker asked a question".to_owned()),
        WorkerEnding::NoStatus => StageRunEnding::Failed("the worker did not end its run with STATUS: DONE".to_owned()),
    }
}

/// The stage of a pending agent stage check whose worker answered wrongly: a settled, step-less result, so that the
/// second try can be released through the ownership machinery, which reads the check the wrong result was judged on.
fn mark_stage_agent_settled(pending: &mut Pending) {
    pending.stage = Stage::Settled {
        checked: Box::new(Checked {
            step: None,
            files: Vec::new(),
            head: None,
            committed: false,
            outside: Vec::new(),
            found: None,
        }),
        settlement: Settlement::Again { reasons: Vec::new() },
    };
}

/// Logs a finished agent stage check at info when it passed and at warn otherwise, with its result fields.
fn log_finished(meta: &StageAgentRequest, record: &StageCheckRecord, result: StageCheckResult) {
    match result {
        StageCheckResult::Passed => tracing::info!(
            event = LogEvent::StageCheckFinished.as_str(),
            team = %meta.team,
            task = %meta.task,
            stage = meta.stage.as_str(),
            check = record.check.as_str(),
            commit = meta.commit.as_str(),
            outcome = record.outcome.as_str(),
            log = %record.log.as_path().display(),
            "a stage check finished"
        ),
        StageCheckResult::Failed { exit_code } => tracing::warn!(
            event = LogEvent::StageCheckFinished.as_str(),
            team = %meta.team,
            task = %meta.task,
            stage = meta.stage.as_str(),
            check = record.check.as_str(),
            commit = meta.commit.as_str(),
            outcome = record.outcome.as_str(),
            exit_code = exit_code.get(),
            log = %record.log.as_path().display(),
            "a stage check finished"
        ),
        StageCheckResult::TimedOut => tracing::warn!(
            event = LogEvent::StageCheckFinished.as_str(),
            team = %meta.team,
            task = %meta.task,
            stage = meta.stage.as_str(),
            check = record.check.as_str(),
            commit = meta.commit.as_str(),
            outcome = record.outcome.as_str(),
            log = %record.log.as_path().display(),
            "a stage check finished"
        ),
    }
}

impl Owner {
    /// The key of one agent check of `task`, `stage` and `commit`.
    fn stage_agent_key(task: &TaskId, stage: StageName, commit: &CommitId, check: &CheckName) -> StageAgentKey {
        StageAgentKey {
            task: task.clone(),
            stage,
            commit: commit.clone(),
            check: check.clone(),
        }
    }

    /// Starts a pool request for every `agent` check of `checks` that has no record yet at `stage` and `commit`, or
    /// records the check failed at once when the repository has no pool worker. A failure to ask is logged and tried
    /// again at the next look, because no record was written.
    pub(in crate::daemon::owner) async fn start_agent_stage_checks(
        &mut self,
        team: &TeamId,
        lead: &Lead,
        run: StageRun<'_>,
        checks: &[StageCheck],
    ) {
        let agent_checks: Vec<StageCheck> = checks.iter().filter(|check| check.is_agent()).cloned().collect();
        if agent_checks.is_empty() {
            return;
        }
        if let Err(error) = self.ask_agent_stage_checks(team, lead, run, &agent_checks).await {
            tracing::warn!(
                event = LogEvent::WorkerRequestDamaged.as_str(),
                team = %team,
                task = %lead.task,
                stage = run.stage.as_str(),
                commit = run.commit.as_str(),
                error = %error_chain(&error),
                "an agent stage check cannot be asked now: it is tried again at the next look"
            );
        }
    }

    /// The marker file of the agent stage check `request` of `task`, in the daemon's protected records directory.
    fn stage_agent_marker_path(&self, task: &TaskId, request: RequestId) -> PathBuf {
        self.parts
            .store
            .home()
            .records_dir(task)
            .join(format!("stage-agent-request-{}.json", request.number()))
    }

    /// Writes the marker that keeps the kind of the agent stage check `request` of `task` across a daemon restart, so
    /// the answer of an earlier daemon is told from an ordinary worker result by typed state, not by its text.
    async fn mark_stage_agent_request(&self, task: &TaskId, request: RequestId) -> Result<(), OwnerError> {
        let dir = self.parts.store.home().records_dir(task);
        tokio::fs::create_dir_all(&dir)
            .await
            .map_err(|source| OwnerError::StageAgentMarker { path: dir, source })?;
        let path = self.stage_agent_marker_path(task, request);
        tokio::fs::write(&path, format!("{}\n", request.number()))
            .await
            .map_err(|source| OwnerError::StageAgentMarker { path, source })
    }

    /// Removes the marker of the agent stage check `request` of `task` once its answer is settled.
    async fn remove_stage_agent_marker(&self, task: &TaskId, request: RequestId) {
        let path = self.stage_agent_marker_path(task, request);
        match tokio::fs::remove_file(&path).await {
            Ok(()) => {}
            Err(source) if source.kind() == std::io::ErrorKind::NotFound => {}
            Err(source) => {
                tracing::warn!(
                    event = LogEvent::WorkerRequestDamaged.as_str(),
                    request = %request,
                    path = %path.display(),
                    error = %error_chain(&source),
                    "the marker of an agent stage check cannot be removed"
                );
            }
        }
    }

    /// The fallible part of [`Owner::start_agent_stage_checks`].
    async fn ask_agent_stage_checks(
        &mut self,
        team: &TeamId,
        lead: &Lead,
        run: StageRun<'_>,
        checks: &[StageCheck],
    ) -> Result<(), OwnerError> {
        let stored = self.parts.store.load_stage_records(&lead.task).await?;
        // A record settles its check unless this stage run is asked to rerun an outcome like it: `before_task_closes`
        // and the after-merge rerun rerun a failed check, exactly as they do for a command check.
        let recorded = |check: &CheckName| {
            stored.iter().any(|record| {
                record.stage == run.stage
                    && record.commit == *run.commit
                    && &record.check == check
                    && !run.again.reruns(record.outcome)
            })
        };
        let missing: Vec<StageCheck> = checks.iter().filter(|check| !recorded(check.name())).cloned().collect();
        if missing.is_empty() {
            return Ok(());
        }
        let workers = self.parts.settings.config.worker_agents().to_vec();
        if workers.is_empty() {
            for check in &missing {
                let meta = self.stage_agent_meta(team, lead, run.pr, run.stage, run.commit, check);
                let report = "no pool worker is configured\n";
                self.record_stage_agent_result(
                    &meta,
                    StageCheckResult::Failed {
                        exit_code: NO_VERDICT_EXIT,
                    },
                    report,
                )
                .await?;
            }
            // A stage that does not poll (after-merge) settles here; the acceptance settles in its own look. Boxed
            // because settling an acceptance starts its checks again, which comes back here.
            Box::pin(self.maybe_finish_stage(team, &lead.task, run.pr, run.stage, run.commit)).await?;
            return Ok(());
        }
        let Some(source) = self.stage_source(team, lead, run.stage).await else {
            return Ok(());
        };
        for check in &missing {
            let key = Self::stage_agent_key(&lead.task, run.stage, run.commit, check.name());
            if self.stage_agents.request_of(&key).is_some() {
                continue;
            }
            let mut meta = self.stage_agent_meta(team, lead, run.pr, run.stage, run.commit, check);
            meta.source = source.clone();
            if let Some(request) = self.ask_one_agent_stage_check(lead, check, &meta).await? {
                self.stage_agents.by_key.insert(key, request);
                self.stage_agents.by_request.insert(request, meta);
            }
        }
        Ok(())
    }

    /// The bookkeeping of one agent stage check.
    fn stage_agent_meta(
        &self,
        team: &TeamId,
        lead: &Lead,
        pr: Option<PrNumber>,
        stage: StageName,
        commit: &CommitId,
        check: &StageCheck,
    ) -> StageAgentRequest {
        StageAgentRequest {
            team: team.clone(),
            task: lead.task.clone(),
            pr,
            stage,
            commit: commit.clone(),
            check: check.name().clone(),
            source: self.parts.store.home().absolute_root().clone(),
            last_ending: None,
            earlier: Vec::new(),
        }
    }

    /// Asks the pool for one agent stage check; `None` when the request cannot be made now.
    async fn ask_one_agent_stage_check(
        &mut self,
        lead: &Lead,
        check: &StageCheck,
        meta: &StageAgentRequest,
    ) -> Result<Option<RequestId>, OwnerError> {
        let Some(checklist_name) = check.checklist() else {
            tracing::warn!(
                event = LogEvent::RulesEntryIgnored.as_str(),
                team = %meta.team,
                task = %meta.task,
                check = check.name().as_str(),
                "an agent stage check names no checklist: it cannot be asked"
            );
            return Ok(None);
        };
        let Some(checklist_text) = self.parts.rules.checklist(&lead.repo, checklist_name) else {
            tracing::warn!(
                event = LogEvent::RulesEntryIgnored.as_str(),
                team = %meta.team,
                task = %meta.task,
                check = check.name().as_str(),
                checklist = checklist_name.as_str(),
                "the checklist of an agent stage check was not read at start: it cannot be asked"
            );
            return Ok(None);
        };
        let identity = agent_runtime::git::CommitIdentity::for_agent(self.parts.settings.config.git(), &lead.agent);
        let source_git = self.git_for_checkout(&meta.source, identity);
        let branch = match source_git.current_branch().await {
            Ok(Some(branch)) => branch,
            Ok(None) => {
                tracing::warn!(
                    event = LogEvent::GitCallFailed.as_str(),
                    team = %meta.team,
                    task = %meta.task,
                    "the checkout of an agent stage check has a detached head: it cannot be asked"
                );
                return Ok(None);
            }
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::GitCallFailed.as_str(),
                    team = %meta.team,
                    task = %meta.task,
                    error = %error_chain(&error),
                    "the branch of an agent stage check's checkout cannot be read: it cannot be asked"
                );
                return Ok(None);
            }
        };
        let worktree = meta.source.clone();
        let dispatcher_path = self.parts.engine.agent_binary_dir().as_path().join("agent");
        let dispatcher: Program = path_text(&dispatcher_path)?.parse()?;
        let body = self.parts.team_texts.render(
            TeamPrompt::StageCheckRequest,
            &Variables::new()
                .with("check", check.name().as_str())?
                .with("stage", meta.stage.as_str())?
                .with("commit", meta.commit.as_str())?
                .with("checklist", checklist_text)?,
        )?;
        let text = format!("{}\n\n{}", title_of(check.name(), meta.stage, &meta.commit), body);
        let delegation = Delegation {
            step: None,
            team: meta.team.clone(),
            requester: lead.agent.clone(),
            task: lead.task.clone(),
            repo: lead.repo.clone(),
            branch,
            worktree,
            dispatcher,
            request: text,
            context: String::new(),
        };
        let workers = self.parts.settings.config.worker_agents().to_vec();
        let request = self.parts.bus.delegate_with_workers(&delegation, &workers).await?;
        if let Err(error) = self.mark_stage_agent_request(&meta.task, request).await {
            let update = DelegationUpdate {
                status: Some(DelegationStatus::Failed),
                task: None,
                summary: Some("the agent stage check could not be recorded".to_owned()),
            };
            if let Err(close) = self.parts.bus.helper_set(request, &update).await {
                tracing::warn!(
                    event = LogEvent::BusDown.as_str(),
                    request = %request,
                    error = %error_chain(&close),
                    "the request of an agent stage check cannot be closed after its marker failed"
                );
            }
            return Err(error);
        }
        tracing::info!(
            event = LogEvent::RequestDelegated.as_str(),
            team = %meta.team,
            task = %meta.task,
            request = %request,
            stage = meta.stage.as_str(),
            check = check.name().as_str(),
            commit = meta.commit.as_str(),
            "a worker is asked to judge an agent stage check"
        );
        Ok(Some(request))
    }

    /// Whether the pool has a worker of a provider other than `failed_provider` that is not in an active crew.
    pub(in crate::daemon::owner) fn pool_has_other_provider(&self, failed_provider: &str) -> bool {
        self.parts.settings.config.worker_agents().iter().any(|name| {
            self.parts.settings.config.agent(name).is_some_and(|agent| {
                agent_core::decide::pool::provider_of(agent.cli, agent.model.as_ref()) != failed_provider
                    && !self.is_in_active_crew(name)
            })
        })
    }

    /// Records how the current worker's run of a stage check ended, so the settlement can judge it. Called from the
    /// end of a pool worker's run.
    pub(in crate::daemon::owner) fn keep_stage_agent_ending(&mut self, request: RequestId, ending: StageRunEnding) {
        if let Some(meta) = self.stage_agents.by_request.get_mut(&request) {
            meta.last_ending = Some(ending);
        }
    }

    /// Whether `request` is an agent stage check this daemon asked.
    pub(in crate::daemon::owner) fn is_agent_stage_request(&self, request: RequestId) -> bool {
        self.stage_agents.by_request.contains_key(&request)
    }

    /// Whether the result of `pending` is an agent stage check, of this daemon or of an earlier one. The kind is kept
    /// in this daemon's state and, across a restart, in the request's marker file in the requester's protected records
    /// directory; a pending without the marker is an ordinary worker result. A marker that cannot be read leaves the
    /// pending for the next look rather than delivering it as an ordinary result.
    pub(in crate::daemon::owner) async fn stage_agent_pending(&self, pending: &Pending) -> PendingIs {
        if self.is_agent_stage_request(pending.request) {
            return PendingIs::StageCheck;
        }
        let path = self.stage_agent_marker_path(&pending.requester_task, pending.request);
        match tokio::fs::try_exists(&path).await {
            Ok(true) => PendingIs::StageCheck,
            Ok(false) => PendingIs::Ordinary,
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::WorkerRequestDamaged.as_str(),
                    request = %pending.request,
                    path = %path.display(),
                    error = %error_chain(&error),
                    "the marker of an agent stage check cannot be read: the pending is left for the next look"
                );
                PendingIs::Unknown
            }
        }
    }

    /// Whether `pending` is settled by the stage-check settlement instead of as a worker result. `true` means this call
    /// handled it.
    ///
    /// # Errors
    /// [`OwnerError`] when the record, the log or the bus cannot be written.
    pub(in crate::daemon::owner) async fn stage_agent_settled(
        &mut self,
        task_dir: &Path,
        pending: &Pending,
        workspace: Option<&RequestWorkspace>,
    ) -> Result<bool, OwnerError> {
        // A pending at `Settled` is this daemon's own worker result being published: an agent stage check keeps that
        // stage only in memory and is removed before the next look, so its bus request never has to say what it is.
        if matches!(pending.stage, Stage::Settled { .. }) {
            return Ok(false);
        }
        match self.stage_agent_pending(pending).await {
            PendingIs::StageCheck => {
                Box::pin(self.settle_stage_agent(task_dir, pending.clone(), workspace)).await?;
                Ok(true)
            }
            PendingIs::Ordinary => Ok(false),
            // The bus cannot say what the pending is now: it is left untouched for the next look.
            PendingIs::Unknown => Ok(true),
        }
    }

    /// Settles the agent stage check whose pending `pending` is, called before the ordinary worker result handling.
    ///
    /// # Errors
    /// [`OwnerError`] when a record, a log or the bus cannot be written.
    pub(in crate::daemon::owner) async fn settle_stage_agent(
        &mut self,
        task_dir: &Path,
        mut pending: Pending,
        workspace: Option<&RequestWorkspace>,
    ) -> Result<(), OwnerError> {
        let Some(meta) = self.stage_agents.by_request.get(&pending.request).cloned() else {
            return self.drop_stage_orphan(task_dir, &pending, workspace).await;
        };
        match meta.last_ending.clone() {
            Some(StageRunEnding::Done) => match stage_check_verdict::parse(&pending.summary) {
                StageCheckVerdict::Pass => {
                    self.finish_stage_agent(
                        &meta,
                        &pending,
                        StageCheckResult::Passed,
                        &pending.summary,
                        task_dir,
                        workspace,
                    )
                    .await
                }
                StageCheckVerdict::Fail { .. } => {
                    self.finish_stage_agent(
                        &meta,
                        &pending,
                        StageCheckResult::Failed { exit_code: FAILED_EXIT },
                        &pending.summary,
                        task_dir,
                        workspace,
                    )
                    .await
                }
                StageCheckVerdict::Unclear => {
                    mark_stage_agent_settled(&mut pending);
                    let report = attempt_report(&pending.worker, &pending.summary);
                    self.bad_stage_agent_answer(&meta, &pending, report, task_dir, workspace)
                        .await
                }
            },
            Some(StageRunEnding::TimedOut) => {
                mark_stage_agent_settled(&mut pending);
                let report = attempt_report(&pending.worker, "the worker ran out of time");
                self.bad_stage_agent_answer(&meta, &pending, report, task_dir, workspace)
                    .await
            }
            Some(StageRunEnding::Failed(reason)) => {
                mark_stage_agent_settled(&mut pending);
                let report = attempt_report(&pending.worker, &reason);
                self.bad_stage_agent_answer(&meta, &pending, report, task_dir, workspace)
                    .await
            }
            None => self.drop_stage_orphan(task_dir, &pending, workspace).await,
        }
    }

    /// Records the verdict of an agent stage check and settles the stage.
    async fn finish_stage_agent(
        &mut self,
        meta: &StageAgentRequest,
        pending: &Pending,
        result: StageCheckResult,
        report: &str,
        task_dir: &Path,
        workspace: Option<&RequestWorkspace>,
    ) -> Result<(), OwnerError> {
        self.record_stage_agent_result(meta, result, report).await?;
        let passed = result == StageCheckResult::Passed;
        self.answer_stage_agent(&pending.request, passed, report).await?;
        if passed {
            self.pool_dispatch.turns.succeeded(&pending.worker);
        } else {
            self.pool_dispatch.turns.failed(&pending.worker);
        }
        Self::drop_try(task_dir, pending.request);
        self.drop_settled(task_dir, pending, workspace).await?;
        self.remove_stage_agent_marker(&meta.task, pending.request).await;
        self.stage_agents.forget(pending.request);
        self.finish_stage_agent_look(meta).await
    }

    /// A wrong answer of an agent stage check: once more to a worker of another provider, else failed with exit code 2.
    async fn bad_stage_agent_answer(
        &mut self,
        meta: &StageAgentRequest,
        pending: &Pending,
        report: String,
        task_dir: &Path,
        workspace: Option<&RequestWorkspace>,
    ) -> Result<(), OwnerError> {
        let tried = self.try_of(pending);
        let failed_provider = self.provider_of_agent(&pending.worker);
        if tried.number == 1 && meta.earlier.is_empty() && self.pool_has_other_provider(&failed_provider) {
            // The second try is kept only when it was recorded: a transient bus error in `give_again` leaves the
            // request `Running` on the bus, so the pending must stay for the next look instead of being deleted.
            if self.give_again(pending, &[report]).await?
                || (workspace.is_some() && self.again.contains_key(&pending.request))
            {
                self.keep_stage_agent_ending(pending.request, StageRunEnding::Failed(String::new()));
                self.drop_settled(task_dir, pending, workspace).await?;
            }
            return Ok(());
        }
        let earlier: Vec<String> = meta
            .earlier
            .iter()
            .cloned()
            .chain(tried.earlier.iter().cloned())
            .collect();
        let report = second_failure_report(&earlier, &report);
        self.record_stage_agent_result(
            meta,
            StageCheckResult::Failed {
                exit_code: NO_VERDICT_EXIT,
            },
            &report,
        )
        .await?;
        self.answer_stage_agent(&pending.request, false, &report).await?;
        self.pool_dispatch.turns.failed(&pending.worker);
        Self::drop_try(task_dir, pending.request);
        self.drop_settled(task_dir, pending, workspace).await?;
        self.remove_stage_agent_marker(&meta.task, pending.request).await;
        self.stage_agents.forget(pending.request);
        self.finish_stage_agent_look(meta).await
    }

    /// The CLI of `failed`, the first pool worker, for the retry after `request` waited out `[workers] wait_seconds`;
    /// `None` when its CLI is not configured, which is logged and skips the retry.
    pub(in crate::daemon::owner) fn wait_expired_retry_cli(
        &self,
        team: &TeamId,
        task: &TaskId,
        request: RequestId,
        failed: &AgentName,
    ) -> Option<CliKind> {
        let Some(cli) = self.cli_of(failed) else {
            tracing::warn!(
                event = LogEvent::WorkerRequestDamaged.as_str(),
                team = %team,
                task = %task,
                request = %request,
                worker = %failed,
                "the first pool worker has no configured CLI: the agent stage check is not retried"
            );
            return None;
        };
        Some(cli)
    }

    /// A stage-check request nobody took within `[workers] wait_seconds` was returned by the pool: it goes once more to
    /// a worker of another provider, or a second such end records `failed` with exit code 2.
    ///
    /// # Errors
    /// [`OwnerError`] when the record, the log or the bus cannot be written.
    pub(in crate::daemon::owner) async fn stage_agent_wait_expired(
        &mut self,
        request: RequestId,
    ) -> Result<(), OwnerError> {
        let Some(meta) = self.stage_agents.by_request.get(&request).cloned() else {
            return Ok(());
        };
        let report = "no pool worker took the request within [workers] wait_seconds".to_owned();
        let retried = self.again.get(&request).cloned();
        let already_retried = retried.is_some() || !meta.earlier.is_empty();
        if !already_retried {
            let workers = self.parts.settings.config.worker_agents().to_vec();
            if let Some(failed) = workers.first() {
                let failed_cli = self.wait_expired_retry_cli(&meta.team, &meta.task, request, failed);
                let failed_provider = self.provider_of_agent(failed);
                if self.pool_has_other_provider(&failed_provider)
                    && let Some(failed_cli) = failed_cli
                {
                    let update = DelegationUpdate {
                        status: Some(DelegationStatus::Queued),
                        task: None,
                        summary: None,
                    };
                    self.parts.bus.helper_set(request, &update).await?;
                    // Nobody took the request, so no worker is penalised: it is not a failure of the first worker.
                    // Its provider is used only to pick a worker of another provider for the second try.
                    if let Some(stored) = self.stage_agents.by_request.get_mut(&request) {
                        stored.earlier.push(report.clone());
                    }
                    self.again.insert(
                        request,
                        Again {
                            team: meta.team.clone(),
                            worker: failed.clone(),
                            failed_cli,
                            failed_provider,
                            tried: Try {
                                number: 2,
                                earlier: Vec::new(),
                            },
                            reason: report,
                        },
                    );
                    self.look_at(&meta.team);
                    return Ok(());
                }
            }
        }
        let mut earlier = meta.earlier.clone();
        if let Some(again) = &retried {
            earlier.extend(again.tried.earlier.iter().cloned());
        }
        let report = second_failure_report(&earlier, &report);
        self.again.remove(&request);
        self.record_stage_agent_result(
            &meta,
            StageCheckResult::Failed {
                exit_code: NO_VERDICT_EXIT,
            },
            &report,
        )
        .await?;
        self.answer_stage_agent(&request, false, &report).await?;
        self.remove_stage_agent_marker(&meta.task, request).await;
        self.stage_agents.forget(request);
        self.finish_stage_agent_look(&meta).await
    }

    /// Lets the stage go on after an agent check was recorded: the team is looked at again, and a stage that does not
    /// poll (acceptance, after-merge) is finished here.
    async fn finish_stage_agent_look(&mut self, meta: &StageAgentRequest) -> Result<(), OwnerError> {
        self.maybe_finish_stage(&meta.team, &meta.task, meta.pr, meta.stage, &meta.commit)
            .await?;
        self.look_at(&meta.team);
        Ok(())
    }

    /// Answers the bus for an agent stage check: its status, without telling the lead anything.
    async fn answer_stage_agent(&mut self, request: &RequestId, passed: bool, summary: &str) -> Result<(), OwnerError> {
        let update = DelegationUpdate {
            status: Some(if passed {
                DelegationStatus::Done
            } else {
                DelegationStatus::Failed
            }),
            task: None,
            summary: Some(summary.to_owned()),
        };
        self.parts.bus.helper_set(*request, &update).await?;
        Ok(())
    }

    /// Drops a pending of an agent stage check that this daemon did not ask: an answer of an earlier daemon is ignored
    /// without a record, and the worker's workspace is thrown away. The request is closed on the bus, so its worker is
    /// free for the check this daemon asked again.
    async fn drop_stage_orphan(
        &mut self,
        task_dir: &Path,
        pending: &Pending,
        workspace: Option<&RequestWorkspace>,
    ) -> Result<(), OwnerError> {
        tracing::warn!(
            event = LogEvent::WorkerRequestDamaged.as_str(),
            request = %pending.request,
            "an answer for an agent stage check of an earlier daemon is ignored"
        );
        let update = DelegationUpdate {
            status: Some(DelegationStatus::Failed),
            task: None,
            summary: Some("the request belongs to an earlier daemon".to_owned()),
        };
        if let Err(error) = self.parts.bus.helper_set(pending.request, &update).await {
            // A request the bus no longer holds needs no closing; any other failure is tried again at the next look,
            // because the pending file is still there.
            if error.class() != Some(FailureClass::NotFound) {
                return Err(OwnerError::RequestBus(error));
            }
        }
        Self::drop_try(task_dir, pending.request);
        self.drop_settled(task_dir, pending, workspace).await?;
        self.remove_stage_agent_marker(&pending.requester_task, pending.request)
            .await;
        Ok(())
    }

    /// Writes the report of an agent stage check to its own `stage-<n>.log`, records the result and logs the end.
    async fn record_stage_agent_result(
        &mut self,
        meta: &StageAgentRequest,
        result: StageCheckResult,
        report: &str,
    ) -> Result<StageCheckRecord, OwnerError> {
        let (path, log) = self.claim_stage_agent_log(&meta.task).await?;
        tokio::fs::write(&path, report.as_bytes())
            .await
            .map_err(|source| OwnerError::WriteRecord {
                path: path.clone(),
                source,
            })?;
        let finished_at = Timestamp::now(&self.parts.clock)?;
        let record = StageCheckRecord::new(
            meta.stage,
            meta.check.clone(),
            meta.commit.clone(),
            result,
            log,
            finished_at,
        );
        self.parts.store.upsert_stage_record(&meta.task, &record).await?;
        log_finished(meta, &record, result);
        Ok(record)
    }

    /// Claims the first unused `stage-<n>.log` of `task`, writing nothing yet, and returns its path and absolute form.
    async fn claim_stage_agent_log(&self, task: &TaskId) -> Result<(std::path::PathBuf, AbsolutePath), OwnerError> {
        let home = self.parts.store.home();
        let mut number = NonZeroU32::MIN;
        loop {
            let path = home.stage_log(task, number);
            let made = tokio::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
                .await;
            match made {
                Ok(_claimed) => {
                    let text = path.to_str().ok_or_else(|| OwnerError::WriteRecord {
                        path: path.clone(),
                        source: std::io::Error::new(std::io::ErrorKind::InvalidInput, "not UTF-8"),
                    })?;
                    let log = text.parse().map_err(|source| OwnerError::WriteRecord {
                        path: path.clone(),
                        source: std::io::Error::new(std::io::ErrorKind::InvalidInput, source),
                    })?;
                    return Ok((path, log));
                }
                Err(source) if source.kind() == std::io::ErrorKind::AlreadyExists => {
                    number = number.checked_add(1).ok_or_else(|| OwnerError::WriteRecord {
                        path: path.clone(),
                        source: std::io::Error::new(std::io::ErrorKind::InvalidInput, "no free log number"),
                    })?;
                }
                Err(source) => {
                    return Err(OwnerError::WriteRecord { path, source });
                }
            }
        }
    }
}
