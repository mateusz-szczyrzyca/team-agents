//! Automatic delegation of eligible steps in a holder's plan.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use agent_core::config::{Program, RepoName};
use agent_core::decide::worker_steps::{
    self, RefusedSteps, RequestFloor, ReturnDelivery, WorkerStep, WorkerStepNotices, WorkerStepReturns, WorkerSteps,
};
use agent_core::ids::{AgentName, RoundId, TaskId, TeamId};
use agent_core::kinds::Role;
use agent_core::log::LogEvent;
use agent_core::plan::{Plan, Step, parse_plan};
use agent_core::prompt::{TeamPrompt, Variables};
use agent_core::repo_path::PathPatterns;
use agent_core::state::Timestamp;
use agent_core::status::TaskStatus;
use agent_core::task_list::MAX_TASK_LIST_BYTES;
use agent_runtime::agentbus::{DelegateRefusal, Delegation, DelegationStatus, Outgoing, StepRequest};
use agent_runtime::process::error_chain;
use agent_runtime::text_file::{read_text_file, replace_text_file};

use super::{Owner, OwnerError, item_line_of_task};

/// The task's record of the highest request of an earlier item ([`RequestFloor`]).
const REQUEST_FLOOR: &str = "worker-step-floor.json";

/// Why assignment facts cannot be read or retained.
#[derive(Debug, thiserror::Error)]
pub(crate) enum WorkerStepsError {
    /// A bounded protocol file cannot be read.
    #[error("cannot read worker-step file {path:?}")]
    Read {
        /// The plan or record being read.
        path: PathBuf,
        /// The underlying read failure.
        source: agent_runtime::text_file::TextFileError,
    },
    /// A protocol record cannot be decoded or encoded.
    #[error("cannot encode or decode worker-step record {path:?}")]
    Json {
        /// The record being processed.
        path: PathBuf,
        /// The JSON failure.
        source: serde_json::Error,
    },
    /// An atomic replacement failed.
    #[error("cannot save worker-step record")]
    Write(#[from] agent_runtime::text_file::ReplaceError),
    /// The task's directory for its records cannot be created.
    #[error("cannot create worker-step directory {path:?}")]
    Directory {
        /// The task's directory.
        path: PathBuf,
        /// The filesystem failure.
        source: std::io::Error,
    },
    /// A record of another item's plan cannot be removed.
    #[error("cannot remove worker-step record {path:?}")]
    Remove {
        /// The record being removed.
        path: PathBuf,
        /// The filesystem failure.
        source: std::io::Error,
    },
    /// A path has no UTF-8 representation.
    #[error("worker-step path {0:?} is not UTF-8")]
    Path(PathBuf),
    /// The branch cannot be read.
    #[error("cannot read worker-step branch")]
    Git(#[from] agent_runtime::git::GitError),
}

/// The immutable request context of one plan holder.
#[derive(Debug)]
struct Holder {
    /// Team on whose bus the request is made.
    team: TeamId,
    /// Repository containing the plan.
    repo: RepoName,
    /// Holder, rather than the daemon, requesting the worker.
    agent: AgentName,
    /// Task owning the plan and records.
    task: TaskId,
    /// Item title included in the worker's goal.
    title: String,
}

impl Owner {
    /// Forgets the worker-step records of another item's plan before a run of `rounds` starts.
    ///
    /// The records are keyed by step numbers that every item's plan reuses: kept, they would hand a new item's step
    /// back at once or never give it to a worker. They belong to the item of the task's last run with a round. The
    /// plan in the worktree is still that item's until the holder rewrites it or seeding replaces it, so its text is
    /// pinned as refused: its steps are not given out again while it stands unchanged.
    ///
    /// # Errors
    /// Returns [`OwnerError`] if the task disappeared or the plan or the refusal record cannot be read or written.
    pub(super) async fn forget_worker_steps_of_another_item(
        &self,
        task: &TaskId,
        rounds: &[RoundId],
    ) -> Result<(), OwnerError> {
        let found = self
            .parts
            .state
            .find_task(task)
            .ok_or_else(|| OwnerError::LostTask { task: task.clone() })?;
        let now = found.team.scopes_of(rounds);
        let Some(last) = found
            .member
            .runs()
            .iter()
            .rev()
            .map(|run| found.team.scopes_of(run.rounds()))
            .find(|scopes| !scopes.is_empty())
        else {
            return Ok(());
        };
        if now.is_empty() || last.iter().any(|old| now.iter().any(|scope| old.item == scope.item)) {
            return Ok(());
        }
        let directory = self.parts.store.home().records_dir(task);
        let worktree = self.parts.store.home().worktree_dir(found.team.repo(), task);
        // The pin is durable before the records go: a crash in between leaves the old plan refused, not re-given.
        let refusals = directory.join("worker-step-refusals.json");
        let pinned = read(&worktree.join(".agent/plan.md")).await?.and_then(|source| {
            parse_plan(&source).ok().map(|plan| RefusedSteps {
                steps: plan.steps().map(Step::id).collect(),
                plan: source,
            })
        });
        match pinned {
            Some(refused) => {
                // A task that never kept a record may have no directory yet.
                tokio::fs::create_dir_all(&directory)
                    .await
                    .map_err(|source| WorkerStepsError::Directory {
                        path: directory.clone(),
                        source,
                    })?;
                save(&refusals, serde_json::to_value(&refused)).await?;
            }
            None => remove_record(refusals).await?,
        }
        // The earlier item's requests stay on the bus under step numbers the new plan reuses (#1007).
        self.raise_request_floor(task, &directory).await?;
        // The claims go first: a claim left without its record would adopt the old plan's request again.
        for name in [
            "worker-step-claims.json",
            "worker-steps.json",
            "worker-step-notices.json",
            "worker-step-returns.json",
        ] {
            remove_record(directory.join(name)).await?;
        }
        Ok(())
    }

    /// Raises the task's request floor to its highest bus request, so that the next item's dispatch ignores them.
    ///
    /// Without the bus the floor stays where it was and the run still starts: the earlier item's finished requests may
    /// then hold back their step numbers, as before #1007, until the holder makes the step itself.
    ///
    /// # Errors
    /// Returns [`WorkerStepsError`] if the floor record cannot be read or written.
    async fn raise_request_floor(&self, task: &TaskId, directory: &Path) -> Result<(), WorkerStepsError> {
        let requests = match self.parts.bus.helper_dump(task).await {
            Ok(requests) => requests,
            Err(error) => {
                tracing::warn!(event = LogEvent::BusDown.as_str(), task = %task, error = %error_chain(&error), "cannot read the task's requests: the earlier item's requests may hold back its worker steps");
                return Ok(());
            }
        };
        let path = directory.join(REQUEST_FLOOR);
        let floor: RequestFloor = load(&path, |text| serde_json::from_str(text)).await?;
        let raised = floor.raised(
            requests
                .iter()
                .map(|request| worker_steps::RequestId(request.id.number())),
        );
        if raised != floor {
            save(&path, serde_json::to_value(raised)).await?;
        }
        Ok(())
    }

    /// Refreshes the run-side guard's advisory copy; daemon decisions never read that copy.
    pub(super) async fn copy_worker_ledger(&self, task: &TaskId) -> Result<(), WorkerStepsError> {
        let home = self.parts.store.home();
        let copy = home.task_dir(task).join("worker-steps.json");
        match read(&home.records_dir(task).join("worker-steps.json")).await? {
            Some(text) => {
                let directory = home.task_dir(task);
                tokio::fs::create_dir_all(&directory)
                    .await
                    .map_err(|source| WorkerStepsError::Directory {
                        path: directory,
                        source,
                    })?;
                replace_text_file(&copy, &text, 0o600).await?;
            }
            None => remove_record(copy).await?,
        }
        Ok(())
    }

    /// Commits the trusted ledger before publishing its untrusted advisory copy.
    async fn save_worker_ledger(&self, task: &TaskId, record: &WorkerSteps) -> Result<(), WorkerStepsError> {
        save(
            &self.parts.store.home().records_dir(task).join("worker-steps.json"),
            serde_json::to_value(record),
        )
        .await?;
        self.copy_worker_ledger(task).await
    }

    /// Runs automatic assignment from the normal owner look.
    pub(super) async fn look_at_worker_steps(&mut self, team: &TeamId) -> Result<(), OwnerError> {
        // The bound belongs to the repository the team works on: its rules file holds its own steps per task.
        if self.parts.settings.config.workers().steps_per_task() == 0
            || self.parts.settings.config.worker_agents().is_empty()
        {
            return Ok(());
        }
        let directory = self.parts.engine.agent_binary_dir();
        let dispatcher: Program = path_text(&directory.as_path().join("agent"))?.parse()?;
        self.give_worker_steps(team, &dispatcher).await
    }

    /// Gives at most one eligible step of each holder to a worker during this look.
    pub(super) async fn give_worker_steps(&mut self, team: &TeamId, dispatcher: &Program) -> Result<(), OwnerError> {
        if self.parts.settings.config.workers().steps_per_task() == 0
            || self.parts.settings.config.worker_agents().is_empty()
        {
            return Ok(());
        }
        let Some(team) = self.parts.state.team(team) else {
            return Ok(());
        };
        if crate::daemon::team::is_finished(team) || super::round_state::is_stopped(team) {
            return Ok(());
        }
        let holders: Vec<_> = team
            .crew()
            .roster()
            .into_iter()
            .filter(|(role, _)| matches!(role, Role::Solo | Role::Member | Role::Coordinator))
            .filter(|(_, member)| match member.status() {
                TaskStatus::Queued | TaskStatus::Running | TaskStatus::Waiting | TaskStatus::Questions => true,
                TaskStatus::Stopped | TaskStatus::Paused | TaskStatus::Failed | TaskStatus::Done => false,
            })
            .map(|(role, member)| Holder {
                team: team.id().clone(),
                repo: team.repo().clone(),
                agent: member.agent().agent_name(),
                task: member.task().clone(),
                title: item_line_of_task(team, role, member).unwrap_or_else(|| team.id().to_string()),
            })
            .collect();
        for holder in holders {
            if let Err(error) = self.give_worker_step(&holder, dispatcher).await {
                let event = if matches!(&error, OwnerError::RequestBus(_) | OwnerError::Bus { .. }) {
                    LogEvent::BusDown
                } else if matches!(&error, OwnerError::WorkerSteps(WorkerStepsError::Git(_))) {
                    LogEvent::GitCallFailed
                } else {
                    LogEvent::RequestRefused
                };
                // A holder's external failure is retried on the next look; other tasks must still progress.
                tracing::warn!(event = event.as_str(), task = %holder.task, error = %error_chain(&error), "cannot process this holder's automatic worker steps");
            }
        }
        Ok(())
    }

    /// Reads facts before selecting and submitting one step for this task.
    async fn give_worker_step(&mut self, holder: &Holder, dispatcher: &Program) -> Result<(), OwnerError> {
        let worktree = self.parts.store.home().worktree_dir(&holder.repo, &holder.task);
        let plan_path = worktree.join(".agent/plan.md");
        let Some(source) = read(&plan_path).await? else {
            return Ok(());
        };
        let plan = match parse_plan(&source) {
            Ok(plan) => plan,
            Err(error) => {
                // An unreadable plan is ineligible; the normal plan check tells its holder how to repair it.
                tracing::warn!(event = LogEvent::RequestRefused.as_str(), task = %holder.task, error = %error, "automatic worker assignment needs a readable plan");
                return Ok(());
            }
        };
        let directory = self.parts.store.home().records_dir(&holder.task);
        let record_path = directory.join("worker-steps.json");
        let mut record: WorkerSteps = load(&record_path, |text| serde_json::from_str(text)).await?;
        let claims_path = directory.join("worker-step-claims.json");
        let mut claims: BTreeSet<worker_steps::StepId> = load(&claims_path, |text| serde_json::from_str(text)).await?;
        let facts = self.current_item_requests(&holder.task, &directory).await?;
        let now = Timestamp::now(&self.parts.clock)?;
        if worker_steps::recover_claimed_assignments(&mut record, &claims, &facts, now) {
            self.save_worker_ledger(&holder.task, &record).await?;
        }
        // Out is durable before retiring an interrupted submission's claim.
        let pending = claims.len();
        claims.retain(|step| !matches!(record.steps.get(step), Some(WorkerStep::Out { .. })));
        if claims.len() != pending {
            save(&claims_path, serde_json::to_value(&claims)).await?;
        }
        self.notify_worker_assignments(holder, &plan, &record).await?;
        self.return_worker_steps(holder, &plan, &mut record, &facts, now)
            .await?;
        let refused_path = directory.join("worker-step-refusals.json");
        let refused: RefusedSteps = load(&refused_path, |text| serde_json::from_str(text)).await?;
        let default_paths = PathPatterns::default();
        let repo = self.parts.settings.config.repo(&holder.repo);
        let steps_per_task = self.worker_settings_of(&holder.team).steps_per_task();
        let Some(id) = worker_steps::next_assignment_with_paths(
            &plan,
            &source,
            &record,
            &facts,
            &refused,
            steps_per_task,
            repo.map_or(&default_paths, |repo| &repo.worker_paths),
        ) else {
            return Ok(());
        };
        let Some(step) = plan.step(&id) else { return Ok(()) };
        let Some(request) = self.worker_step_request(holder, dispatcher, &plan, step).await? else {
            return Ok(());
        };
        // A crash after bus acceptance must recover this submission without adopting explicit holder requests.
        claims.insert(id);
        save(&claims_path, serde_json::to_value(&claims)).await?;
        match self
            .parts
            .bus
            .delegate_with_workers(&request, self.parts.settings.config.worker_agents())
            .await
        {
            Ok(request) => {
                record.steps.insert(
                    id,
                    WorkerStep::Out {
                        request: worker_steps::RequestId(request.number()),
                        given: now,
                    },
                );
                self.save_worker_ledger(&holder.task, &record).await?;
                claims.remove(&id);
                save(&claims_path, serde_json::to_value(&claims)).await?;
                self.notify_worker_assignments(holder, &plan, &record).await?;
            }
            Err(error) => {
                let Some(cause) = error.delegate_refusal() else {
                    return Err(error.into());
                };
                // A definite refusal cannot have queued work; transport failures retain the recovery claim.
                claims.remove(&id);
                save(&claims_path, serde_json::to_value(&claims)).await?;
                let cause = match cause {
                    DelegateRefusal::StepOut => {
                        // The holder asked for this step itself since the look: its request has the step, and the
                        // next look sees that request and gives the step to no one (#704).
                        tracing::info!(event = LogEvent::WorkerStepWaiting.as_str(), task = %holder.task, step = %id, cause = "step_out", "the step is out to the holder's own request");
                        return Ok(());
                    }
                    DelegateRefusal::NoFreeWorker => "no_free_worker".to_owned(),
                    DelegateRefusal::UnratedResult => "unrated_result".to_owned(),
                    DelegateRefusal::Other(cause) => {
                        refuse_until_plan_changes(refused, source, &refused_path, holder, id, &cause).await?;
                        return Ok(());
                    }
                };
                if worker_steps::record_waiting(&mut record, id, &cause, now) {
                    self.save_worker_ledger(&holder.task, &record).await?;
                    tracing::info!(event = LogEvent::WorkerStepWaiting.as_str(), task = %holder.task, step = %id, cause, "the marked step waits for a worker or result feedback");
                }
            }
        }
        Ok(())
    }
    /// The task's bus requests made for its current item: those at or below the request floor were made for an
    /// earlier item's plan, whose step numbers this plan reuses (#1007).
    async fn current_item_requests(
        &self,
        task: &TaskId,
        directory: &Path,
    ) -> Result<Vec<worker_steps::TaskRequest>, OwnerError> {
        let floor: RequestFloor = load(&directory.join(REQUEST_FLOOR), |text| serde_json::from_str(text)).await?;
        let requests = self.parts.bus.helper_dump(task).await?;
        Ok(requests
            .iter()
            .map(request_fact)
            .filter(|request| floor.admits(request.id))
            .collect())
    }

    /// Persists hand-backs before notifying the holder and before another assignment is considered.
    async fn return_worker_steps(
        &mut self,
        holder: &Holder,
        plan: &Plan,
        record: &mut WorkerSteps,
        requests: &[worker_steps::TaskRequest],
        now: Timestamp,
    ) -> Result<(), OwnerError> {
        let directory = self.parts.store.home().records_dir(&holder.task);
        let path = directory.join("worker-step-returns.json");
        let mut returns: WorkerStepReturns = load(&path, |text| serde_json::from_str(text)).await?;
        if worker_steps::prepare_returns(
            plan,
            record,
            &mut returns,
            now,
            // The deadline belongs to the repository the holder works for: its rules file holds its own minutes.
            self.worker_settings_of(&holder.team).step_wait_minutes(),
            requests,
        ) {
            // Retain the reason first: recovery can replay a pending notice's decision after an interrupted save.
            save(&path, serde_json::to_value(&returns)).await?;
            self.save_worker_ledger(&holder.task, record).await?;
        }
        let pending: Vec<_> = returns
            .notices
            .iter()
            .filter(|(_, notice)| notice.delivery == ReturnDelivery::Pending)
            .map(|(step, notice)| (*step, notice.reason.clone()))
            .collect();
        for (step, reason) in pending {
            let text = self.parts.team_texts.render(
                TeamPrompt::WorkerStepBack,
                &Variables::new()
                    .with("step", step.to_string())?
                    .with("why", reason.clone())?,
            )?;
            self.send_from_harness(&self.recipient_of(&holder.task)?, &Outgoing::Chat { text })
                .await?;
            if let Some(notice) = returns.notices.get_mut(&step) {
                notice.delivery = ReturnDelivery::Sent;
            }
            save(&path, serde_json::to_value(&returns)).await?;
            tracing::info!(event = LogEvent::WorkerStepHandedBack.as_str(), task = %holder.task, step = %step, why = %reason, "the worker step is back with its holder");
        }
        Ok(())
    }

    /// Delivers recovered and newly accepted assignments before another request can be made.
    async fn notify_worker_assignments(
        &mut self,
        holder: &Holder,
        plan: &Plan,
        record: &WorkerSteps,
    ) -> Result<(), OwnerError> {
        let path = self
            .parts
            .store
            .home()
            .records_dir(&holder.task)
            .join("worker-step-notices.json");
        let mut notices: WorkerStepNotices = load(&path, |text| serde_json::from_str(text)).await?;
        for (id, request) in worker_steps::pending_notices(record, &notices) {
            let Some(step) = plan.step(&id) else { continue };
            let files = step
                .files()
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            let request_text = format!("H{}", request.0);
            let text = self.parts.team_texts.render(
                TeamPrompt::WorkerStepGiven,
                &Variables::new()
                    .with("step", id.to_string())?
                    .with("request", request_text.clone())?
                    .with("files", files)?,
            )?;
            self.send_from_harness(&self.recipient_of(&holder.task)?, &Outgoing::Chat { text })
                .await?;
            notices.requests.insert(id, request);
            save(&path, serde_json::to_value(&notices)).await?;
            tracing::info!(event = LogEvent::WorkerStepGiven.as_str(), task = %holder.task, step = %id, request = %request_text, "the harness gave a plan step to a worker");
        }
        Ok(())
    }

    /// Builds the existing delegation protocol using the holder's branch and plan.
    async fn worker_step_request(
        &self,
        holder: &Holder,
        dispatcher: &Program,
        plan: &Plan,
        step: &Step,
    ) -> Result<Option<Delegation>, OwnerError> {
        let worktree = self.parts.store.home().worktree_dir(&holder.repo, &holder.task);
        let plan_path = worktree.join(".agent/plan.md");
        let text = worker_steps::request_for(plan, step, &holder.title, &worktree);
        let worktree_abs: agent_core::config::AbsolutePath = path_text(&worktree)?.parse()?;
        let git = self.task_git_for(&holder.task, &worktree_abs, &holder.agent);
        let Some(branch) = git.current_branch().await.map_err(WorkerStepsError::from)? else {
            return Ok(None);
        };
        let files = text
            .files
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        let Some(check) = text.check else { return Ok(None) };
        let request = Delegation {
            team: holder.team.clone(),
            requester: holder.agent.clone(),
            task: holder.task.clone(),
            repo: holder.repo.clone(),
            branch,
            worktree: path_text(&worktree)?.parse()?,
            dispatcher: dispatcher.clone(),
            request: text.doing.clone(),
            context: String::new(),
            step: Some(StepRequest {
                plan: path_text(&plan_path)?.parse()?,
                step: step.id(),
                files,
                check: check.to_string(),
                doing: text.doing,
                goal: text.goal,
                steps: text.steps,
                returns: text.returns,
            }),
        };
        Ok(Some(request))
    }
}

/// Adapts the bus's closed status enum to the pure decision's facts.
fn request_fact(request: &agent_runtime::agentbus::TaskRequest) -> worker_steps::TaskRequest {
    worker_steps::TaskRequest {
        id: worker_steps::RequestId(request.id.number()),
        step: request.step,
        status: match request.status {
            DelegationStatus::Queued => worker_steps::RequestStatus::Queued,
            DelegationStatus::Starting => worker_steps::RequestStatus::Starting,
            DelegationStatus::Running => worker_steps::RequestStatus::Running,
            DelegationStatus::Done => worker_steps::RequestStatus::Done,
            DelegationStatus::Failed => worker_steps::RequestStatus::Failed,
            DelegationStatus::Unclear => worker_steps::RequestStatus::Unclear,
        },
    }
}

/// Converts a filesystem path at the validated configuration boundary.
pub(super) fn path_text(path: &Path) -> Result<&str, WorkerStepsError> {
    path.to_str().ok_or_else(|| WorkerStepsError::Path(path.to_path_buf()))
}

/// Removes a worker-step record; a record that is already gone is what removal wants.
async fn remove_record(path: PathBuf) -> Result<(), WorkerStepsError> {
    match tokio::fs::remove_file(&path).await {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(WorkerStepsError::Remove { path, source }),
    }
}

/// Reads bounded UTF-8 protocol text, treating an absent file as an empty record.
async fn read(path: &Path) -> Result<Option<String>, WorkerStepsError> {
    read_text_file(path, MAX_TASK_LIST_BYTES)
        .await
        .map(|file| file.map(|file| file.text))
        .map_err(|source| WorkerStepsError::Read {
            path: path.to_path_buf(),
            source,
        })
}

/// Decodes an optional task record; older tasks have none of these sidecars.
async fn load<T: Default>(
    path: &Path,
    decode: impl FnOnce(&str) -> Result<T, serde_json::Error>,
) -> Result<T, WorkerStepsError> {
    read(path)
        .await?
        .map(|text| {
            decode(&text).map_err(|source| WorkerStepsError::Json {
                path: path.to_path_buf(),
                source,
            })
        })
        .transpose()
        .map(Option::unwrap_or_default)
}

/// Writes complete records before making another bus call.
async fn save(path: &Path, value: Result<serde_json::Value, serde_json::Error>) -> Result<(), WorkerStepsError> {
    let value = value.map_err(|source| WorkerStepsError::Json {
        path: path.to_path_buf(),
        source,
    })?;
    if let Some(directory) = path.parent() {
        tokio::fs::create_dir_all(directory)
            .await
            .map_err(|source| WorkerStepsError::Directory {
                path: directory.to_path_buf(),
                source,
            })?;
    }
    replace_text_file(path, &value.to_string(), 0o600).await?;
    Ok(())
}

/// Records that the bus refused step `id` of `holder` for good: it is not given out again while the plan text stays
/// `source`. A changed plan starts a new set of refused steps.
async fn refuse_until_plan_changes(
    mut refused: RefusedSteps,
    source: String,
    refused_path: &Path,
    holder: &Holder,
    id: worker_steps::StepId,
    cause: &str,
) -> Result<(), WorkerStepsError> {
    if refused.plan != source {
        refused = RefusedSteps {
            plan: source,
            steps: BTreeSet::new(),
        };
    }
    refused.steps.insert(id);
    save(refused_path, serde_json::to_value(&refused)).await?;
    tracing::info!(event = LogEvent::WorkerStepWaiting.as_str(), task = %holder.task, step = %id, cause, "the bus refused a marked step until its plan changes");
    Ok(())
}
