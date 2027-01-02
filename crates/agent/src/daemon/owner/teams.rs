//! The owner's side of the team's life: starting a team from a `run`, and keeping it going.
//!
//! The decisions are in `daemon/team`; this carries them out: git for the workspaces, the bus for the members' states,
//! the messages and the requests for workers, the state for the assignments, and the notification that a team is done.
//!
//! The owner looks at a team after something happened to it (a run ended, a team started) and on its clock, because
//! the bus wakes a sleeping member only by marking it `waking` and nothing else tells the daemon, and because an item
//! whose branch could not be started is tried again. A look reconciles the members' states on the bus with the tasks, gives out items, serves the requests
//! for workers and closes the team when its work is over. What cannot be done because the bus is down is kept and tried
//! again at the next look; a failure of the bus never ends the daemon.

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU32;
use std::str::FromStr;

use agent_core::cli::{McpServerKind, RunMode};
use agent_core::config::{AbsolutePath, CommandLine, Config, Minutes, PublicationMode, StageCheck, StageName, Stages};
use agent_core::decide::account_hold::held_until;
use agent_core::decide::account_slot::{AccountSlot, slot_of};
use agent_core::decide::assign::first_free_worker;
use agent_core::decide::pool::{
    LastServed, PoolWorker, Requires, next_pool_worker_in_turn, provider_of, second_try_pool_worker_in_turn,
};
use agent_core::history::{AgentIdentity, CheckpointCause, HistoryEvent, RunStart, RunWhy};
use agent_core::ids::{AgentName, RoundId, RunId, TaskId, TeamId};
use agent_core::kinds::{Role, Tier};
use agent_core::log::LogEvent;
use agent_core::plan::PLAN_FILE;
use agent_core::prompt::{TeamPrompt, Variables};
use agent_core::protocol::{EventKind, Failure, FailureKind, Reply, RunRequest};
use agent_core::state::Acceptance;
use agent_core::state::{
    CommitId, ItemPhase, RunEnd, StageCheckOutcome, StageCheckRecord, StartHold, StartHoldCheck, Team, Timestamp,
};
use agent_core::status::{ItemStatus, RunOutcome, TaskStatus};
use agent_runtime::agentbus::{
    AgentBus, AgentBusError, DelegationRequest, DelegationStatus, DelegationUpdate, FailureClass, MemberState,
    Outgoing, Recipient, RequestId, Woken,
};
use agent_runtime::disk::GIBIBYTE;
use agent_runtime::git::{
    CommitIdentity, DeleteMode, Git, GitError, PickCleared, PickKind, RemoveMode, Revision, WorktreeBranch,
};
use agent_runtime::history::log_decision;
use agent_runtime::process::error_chain;
use agent_runtime::request_workspace::{self, RequestWorkspace, WorkspaceRecord};
use agent_runtime::run::compose::{PromptInput, PromptKind, PromptTexts, SandboxedRun, Serena, compose};
use agent_runtime::run::keep_out_of_git_with_git;
use agent_runtime::run::{RunJob, RunVerdict};
use agent_runtime::team_prompts::TeamPrompts;
use serde_json::json;
use tokio::sync::oneshot;
use tracing::Instrument;

use super::round_state;
use super::rounds::{AutopilotNotice, Lead};
use super::stage_output::read_log_tail;
use super::wakes::Wake;
use super::{Located, Outcome, Owner, OwnerError};
use crate::daemon::gate::{QUEUE, RunAgain, StageCheckJob, StageJob, StageNotQueued};
use crate::daemon::notice::layout_notification;
use crate::daemon::team::WorkerEnd;
use crate::daemon::team::{
    Assigned, BusJob, BusNotice, FormError, Formed, NoticeRenderError, RequestOutcome, TakenIds, Why, Workspace,
    assignable_with_candidates, closing_transitions, failure_reason, form_avoiding, is_finished, item_in_flight,
    notice_for, reconcile, render_notice, render_notice_with_publication, request_outcome, shared_agents, start_item,
    team_done_notification,
};

/// The name the harness puts on the messages it writes to the bus, as the bus itself does.
pub(super) const BUS_SENDER: &str = "agentbus";

/// Something that is to be done on the bus, with the team it is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Outbound {
    /// The team.
    pub(super) team: TeamId,
    /// What is to be done.
    pub(super) job: BusJob,
}

/// A request for a worker that is being served.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Served {
    /// The request.
    pub(super) request: RequestId,
    /// The member that asked and gets the result.
    pub(super) requester: AgentName,
    /// Its task.
    pub(super) requester_task: TaskId,
    /// The worker that serves it.
    pub(super) worker: AgentName,
    /// When the request was given to the worker.
    pub(super) started: Timestamp,
    /// The commit the worker's worktree was at then; `None` when it could not be read.
    pub(super) base: Option<String>,
}

/// The workers of a team and which of them cannot take a request now.
pub(super) struct Workers {
    /// The workers with their tasks, in the configured order.
    pub(super) in_order: Vec<(AgentName, TaskId)>,
    /// The workers that are at work or cannot work.
    pub(super) busy: Vec<AgentName>,
}

/// What is known of a worker agent's availability across the whole installation.
pub(in crate::daemon::owner) struct WorkerAvailability {
    /// Whether the worker has a run going installation-wide.
    pub(in crate::daemon::owner) busy: bool,
    /// How many runs the worker has going installation-wide.
    pub(in crate::daemon::owner) runs: u32,
    /// Whether the worker has an unsettled finished run.
    pub(in crate::daemon::owner) unsettled: bool,
}

/// An owned snapshot used while dispatch mutates the daemon state.
#[derive(Debug)]
struct OwnedPoolWorker {
    /// Configured worker identity.
    name: AgentName,
    /// Provider used for installation-wide rotation.
    provider: String,
    /// Declared requirements this worker can satisfy.
    capabilities: Vec<String>,
    /// Whether another request already reserves this worker.
    busy: bool,
    /// Whether the worker takes no request now, whatever its runs are: it is in an active crew, its provider refused it
    /// or its account is paused. A recount of its runs never lifts it.
    barred: bool,
    /// Ordinary runs counted against the configured limit.
    runs: u32,
    /// Whether a result or cleanup still needs settlement.
    unsettled: bool,
}

/// What taking a request from the bus for a worker came to.
enum Taken {
    /// The worker was given a request.
    Served,
    /// A request of another team was taken and is put back; the worker is still free.
    Held,
    /// There is no request, or the bus cannot say now.
    Nothing,
}

/// A run whose `before_task_starts` checks are still running.
#[derive(Debug)]
pub(in crate::daemon::owner) struct PendingRun {
    /// The request whose team waits for its checks.
    request: RunRequest,
    /// The formed team and workspaces, not yet in the state.
    formed: Formed,
    /// The commit of the base tip the checks judge; the team starts its worktrees from it.
    commit: CommitId,
    /// Producing question to correlate with the new team ID before `state.json` is saved, if any.
    produced_origin: Option<super::rounds::ProducedStartOrigin>,
    /// Where the client's answer goes when the checks end.
    reply: oneshot::Sender<Result<Reply, Failure>>,
}

/// A held team whose `before_task_starts` checks were tried again, and the commit they judged.
#[derive(Debug)]
pub(in crate::daemon::owner) struct HeldCheck {
    /// The held team.
    team: TeamId,
    /// The base commit the retried checks judged.
    commit: CommitId,
}

/// The answer of a `before_task_starts` stage job: the checks of a pending run, or of a held team tried again.
#[derive(Debug)]
pub(in crate::daemon::owner) enum StartCheckAnswer {
    /// The checks of a run that waits for them before it starts.
    Pending {
        /// The formed lead task of the pending run.
        task: TaskId,
        /// The stage job's answer: the records or its failure.
        result: Result<Vec<StageCheckRecord>, Failure>,
    },
    /// The checks of a held team, tried again on the server's base tip.
    Held {
        /// The lead task of the held team.
        task: TaskId,
        /// The held team and the commit its retried checks judged.
        retry: HeldCheck,
        /// The stage job's answer: the records or its failure.
        result: Result<Vec<StageCheckRecord>, Failure>,
    },
}

/// The runs waiting for their `before_task_starts` checks, boxed in the owner to keep its lifecycle futures compact.
#[derive(Debug, Default)]
pub(in crate::daemon::owner) struct StartChecks {
    /// Runs waiting for their checks, by their formed lead task.
    pub(in crate::daemon::owner) pending: BTreeMap<TaskId, PendingRun>,
    /// Held teams whose failed checks are being tried again.
    pub(in crate::daemon::owner) retrying: BTreeSet<TeamId>,
    /// The answers of the start-check stage jobs.
    pub(in crate::daemon::owner) answers: tokio::task::JoinSet<StartCheckAnswer>,
}

/// What one look at a team changed in the state.
#[derive(Debug, Default)]
pub(super) struct Look {
    /// What happened, for the subscribers.
    pub(super) events: Vec<EventKind>,
    /// Whether the state changed and is to be saved.
    pub(super) changed: bool,
}

/// Why a pool worker request cannot be dispatched.
#[derive(Debug, thiserror::Error)]
pub(super) enum PoolDispatchError {
    /// Durable execution ownership could not be established.
    #[error("cannot claim owned worker request")]
    Ownership(#[from] Box<super::OwnerError>),
    /// The requester task was not found in daemon state.
    #[error("requester task {0} not found in state")]
    RequesterNotFound(TaskId),
    /// A task, run, or session ID could not be generated.
    #[error("cannot generate id for pool worker: {0}")]
    GenerateId(#[from] agent_core::ids::GenerateIdError),
    /// A path is invalid or cannot be parsed as an absolute path.
    #[error("invalid path for pool worker: {0}")]
    InvalidPath(#[from] agent_core::config::InvalidValue),
    /// A path is not valid UTF-8.
    #[error("path is not valid UTF-8: {0:?}")]
    NonUtf8Path(std::path::PathBuf),
    /// A git operation on the requester worktree failed.
    #[error("git operation failed on requester worktree: {0}")]
    Git(#[from] agent_runtime::git::GitError),
    /// A request workspace operation failed.
    #[error("workspace error for pool worker: {0}")]
    Workspace(#[from] agent_runtime::request_workspace::WorkspaceError),
    /// The worker agent configuration was not found.
    #[error("worker agent configuration for {0} not found")]
    WorkerConfigNotFound(AgentName),
    /// Prompt composition failed.
    #[error("cannot compose prompt for pool worker: {0}")]
    PromptCompose(#[from] agent_runtime::run::compose::ComposeError),
    /// The briefing of a request taken over cannot be made.
    #[error("cannot brief a worker that takes a request over")]
    Briefing(#[from] super::rounds::prompts::SectionError),
    /// Prompt shaping failed.
    #[error("cannot shape prompt for pool worker: {0}")]
    PromptShape(#[from] crate::daemon::team::TeamPromptError),
    /// Timestamp retrieval failed.
    #[error("cannot get current timestamp: {0}")]
    Timestamp(#[from] agent_core::state::InvalidTimestamp),
}

/// The provenance of a follow-up team: the failed key whose commit its worktrees start from.
pub(super) type FollowUpOf = agent_core::state::FollowUpKey;

impl Owner {
    // ---- starting a team ------------------------------------------------------------------------------------

    /// Refuses starting a team if free disk space is below minimum threshold.
    fn check_disk_for_run(&mut self) -> Result<(), Failure> {
        let Some(free_bytes) = self.check_free_space() else {
            return Err(Failure {
                kind: FailureKind::Refused,
                message: format!(
                    "cannot measure the free disk space of {}: no run starts until it can be measured; see the daemon log",
                    self.parts.store.home().root().display()
                ),
            });
        };
        let min_limit_gb = self.parts.settings.config.disk().min_free_gb;
        let min_limit_bytes = min_limit_gb.saturating_mul(GIBIBYTE);
        if free_bytes < min_limit_bytes {
            let free_gb = free_bytes / GIBIBYTE;
            return Err(Failure {
                kind: FailureKind::Refused,
                message: format!(
                    "not enough free disk space: {free_gb} GB free, minimum is {min_limit_gb} GB; remove build directories or unused worktrees in {}",
                    self.parts.store.home().worktrees_dir().display()
                ),
            });
        }
        Ok(())
    }

    /// Refuses new work for roster agents whose account cannot run within the replacement wait limit.
    ///
    /// # Errors
    /// Returns a refusal naming every affected solo agent, coordinator or member, in roster order.
    fn check_holds_for_run(&self, formed: &Formed, now: Timestamp) -> Result<(), Failure> {
        let config = &self.parts.settings.config;
        let held = held_until(&self.parts.state, config, now);
        let minutes = config.replacement().limit_wait_minutes();
        let wait_limit = time::Duration::minutes(i64::from(minutes));
        let mut refusals = Vec::new();
        for (role, member) in formed.team.crew().roster() {
            match role {
                Role::Solo | Role::Coordinator | Role::Member => {}
                Role::Worker | Role::Reviewer | Role::Investigator | Role::Security => continue,
            }
            let agent = member.agent().name();
            let Some(account) = self.account_named(agent) else {
                continue;
            };
            let Some(end) = held.get(&account).copied().max(self.account_paused_until(agent, now)) else {
                continue;
            };
            // Both timestamps have years 0000..=9999, so their difference fits in Duration.
            // Compare durations to avoid adding the wait limit to a timestamp near its upper bound.
            if end.as_utc() - now.as_utc() > wait_limit {
                refusals.push(format!(
                    "{agent}: account {account} cannot run until {}",
                    self.parts.zone.stamp_minute(end)
                ));
            }
        }
        if refusals.is_empty() {
            return Ok(());
        }
        Err(Failure {
            kind: FailureKind::Refused,
            message: format!(
                "{}; more than {minutes} minutes from now — choose another agent",
                refusals.join("; ")
            ),
        })
    }

    /// The IDs a run request must avoid: those in the state and those of the runs waiting for their start checks.
    fn taken_for_run(&self) -> TakenIds {
        let mut taken = TakenIds::of(&self.parts.state);
        for pending in self.shift_tracking.start_checks.pending.values() {
            taken.insert_team(&pending.formed.team);
        }
        taken
    }

    /// Forms a roster avoiding task and team IDs already present in the state and in pending runs.
    ///
    /// # Errors
    /// Returns the existing run refusal when the requested roster cannot be formed.
    fn form_for_run(&mut self, request: &RunRequest) -> Result<Formed, Failure> {
        let taken = self.taken_for_run();
        form_avoiding(
            request,
            &self.parts.settings.config,
            self.parts.store.home(),
            &self.parts.clock,
            &mut self.parts.rng,
            &taken,
        )
        .map_err(|refusal| refusal_of(&refusal))
    }

    /// Forms and starts the team `request` asks for, or keeps it pending while the repository's `before_task_starts`
    /// checks run; `reply` is answered with the start or the refusal.
    ///
    /// # Errors
    /// [`OwnerError`] when the state cannot be saved.
    pub(super) async fn run_request(
        &mut self,
        request: RunRequest,
        reply: oneshot::Sender<Result<Reply, Failure>>,
    ) -> Result<(), OwnerError> {
        self.run_request_of(request, reply, None).await
    }

    /// [`Owner::run_request`] for the team a failed `follow_up_task` check starts: the team records the source before
    /// it is saved, and its worktrees start from the commit whose checks failed, not from the checkout's base branch,
    /// which nobody moved since the source's pull requests were merged on origin.
    ///
    /// # Errors
    /// [`OwnerError`] when the state cannot be saved.
    pub(super) async fn run_request_of(
        &mut self,
        request: RunRequest,
        reply: oneshot::Sender<Result<Reply, Failure>>,
        follow_up_of: Option<FollowUpOf>,
    ) -> Result<(), OwnerError> {
        self.run_request_inner(request, reply, follow_up_of, None, None).await
    }

    /// [`Owner::run_request`] starting every worktree at `start` (when `Some`) without recording a follow-up key.
    ///
    /// # Errors
    /// [`OwnerError`] when the state cannot be saved.
    pub(super) async fn run_request_at(
        &mut self,
        request: RunRequest,
        reply: oneshot::Sender<Result<Reply, Failure>>,
        start: Option<CommitId>,
        produced_origin: Option<super::rounds::ProducedStartOrigin>,
    ) -> Result<(), OwnerError> {
        self.run_request_inner(request, reply, None, start, produced_origin)
            .await
    }

    /// Shared implementation of [`Self::run_request_of`] and [`Self::run_request_at`].
    async fn run_request_inner(
        &mut self,
        request: RunRequest,
        reply: oneshot::Sender<Result<Reply, Failure>>,
        follow_up_of: Option<FollowUpOf>,
        start: Option<CommitId>,
        produced_origin: Option<super::rounds::ProducedStartOrigin>,
    ) -> Result<(), OwnerError> {
        if let Err(refusal) = self.check_disk_for_run() {
            super::deliver_answer(reply, Err(refusal));
            return Ok(());
        }
        let mut formed = match self.form_for_run(&request) {
            Ok(formed) => formed,
            Err(refusal) => {
                super::deliver_answer(reply, Err(refusal));
                return Ok(());
            }
        };
        let start = match follow_up_of {
            Some(key) => {
                let commit = key.commit.clone();
                formed.team.record_follow_up_key(key);
                Some(commit)
            }
            None => start,
        };
        let now = Timestamp::now(&self.parts.clock)?;
        if let Err(refusal) = self.check_holds_for_run(&formed, now) {
            super::deliver_answer(reply, Err(refusal));
            return Ok(());
        }
        if let Err(refusal) = self.preflight_base(&request, &mut formed).await {
            super::deliver_answer(reply, Err(refusal));
            return Ok(());
        }
        let configured = self.parts.settings.config_for(&request.repo);
        let checks = match configured.repo(&request.repo) {
            Some(repo) => repo.stages().checks(StageName::BeforeTaskStarts).to_vec(),
            None => Vec::new(),
        };
        if checks.is_empty() {
            let answer = self.start_formed_run(&request, formed, start, produced_origin).await?;
            super::deliver_answer(reply, answer);
            return Ok(());
        }
        self.start_checked_run(request, formed, &checks, start, produced_origin, reply)
            .await
    }

    /// Enqueues the `before_task_starts` stage job for `formed` on `start`, or on the checkout's base tip when it is
    /// `None`, and keeps the run pending until it answers.
    async fn start_checked_run(
        &mut self,
        request: RunRequest,
        formed: Formed,
        checks: &[StageCheck],
        start: Option<CommitId>,
        produced_origin: Option<super::rounds::ProducedStartOrigin>,
        reply: oneshot::Sender<Result<Reply, Failure>>,
    ) -> Result<(), OwnerError> {
        let Some(lead) = formed.workspaces.first() else {
            super::deliver_answer(reply, Err(internal("the team has no task")));
            return Ok(());
        };
        let lead_task = lead.task.clone();
        let commit = match start {
            Some(commit) => commit,
            None => match self.checkout_base_tip(&request, &formed).await {
                Ok(commit) => commit,
                Err(failure) => {
                    super::deliver_answer(reply, Err(failure));
                    return Ok(());
                }
            },
        };
        let Some(queue) = self.gate.clone() else {
            super::deliver_answer(
                reply,
                Err(Failure {
                    kind: FailureKind::Internal,
                    message: "this daemon runs without a gate service: it cannot run the before_task_starts checks"
                        .to_owned(),
                }),
            );
            return Ok(());
        };
        let checks = checks.iter().filter_map(StageCheckJob::from_check).collect();
        let (service_reply, answer) = oneshot::channel();
        let job = StageJob {
            task: lead_task.clone(),
            team: formed.team.id().clone(),
            source: request.checkout.clone(),
            stage: StageName::BeforeTaskStarts,
            commit: commit.clone(),
            checks,
            again: RunAgain::Failed,
            cancel: self.shutdown.child_token(),
            reply: service_reply,
            round: None,
            ticket: None,
        };
        if let Err(refused) = queue.enqueue_stage(job) {
            let failure = match refused {
                StageNotQueued::Full => Failure {
                    kind: FailureKind::Refused,
                    message: format!("the stage queue is full: {QUEUE} stage jobs are waiting; ask again later"),
                },
                StageNotQueued::Stopped => Failure {
                    kind: FailureKind::Internal,
                    message: "the daemon is shutting down".to_owned(),
                },
                StageNotQueued::Unavailable => Failure {
                    kind: FailureKind::Internal,
                    message: "this daemon runs without a gate service: it cannot run the before_task_starts checks"
                        .to_owned(),
                },
            };
            super::deliver_answer(reply, Err(failure));
            return Ok(());
        }
        self.shift_tracking.start_checks.pending.insert(
            lead_task.clone(),
            PendingRun {
                request,
                formed,
                commit,
                produced_origin,
                reply,
            },
        );
        self.shift_tracking.start_checks.answers.spawn(async move {
            let result = match answer.await {
                Ok(result) => result,
                Err(error) => Err(Failure {
                    kind: FailureKind::Internal,
                    message: format!("the stage service ended without an answer: {error}"),
                }),
            };
            StartCheckAnswer::Pending {
                task: lead_task,
                result,
            }
        });
        Ok(())
    }

    /// The local base tip the worktrees start from.
    async fn checkout_base_tip(&self, request: &RunRequest, formed: &Formed) -> Result<CommitId, Failure> {
        let Some(lead) = formed.workspaces.first() else {
            return Err(internal("the team has no task"));
        };
        let git = checkout_git(&self.task_git, &self.parts.settings.config, request, &lead.agent);
        match git.branch_tip(&formed.base).await {
            Ok(Some(commit)) => Ok(commit),
            Ok(None) => Err(Failure {
                kind: FailureKind::Invalid,
                message: format!(
                    "the base branch {} is not in the checkout {}: the worktrees start from it",
                    formed.base,
                    request.checkout.as_path().display()
                ),
            }),
            Err(error) => Err(git_failure("cannot look at the base branch of the checkout", &error)),
        }
    }

    /// Finishes the pending run whose `before_task_starts` stage job answered: starts the team when every check passed,
    /// holds it when every failed check waits, or refuses the run and removes what the stage job wrote.
    pub(in crate::daemon::owner) async fn start_check_done(
        &mut self,
        joined: Result<(tokio::task::Id, StartCheckAnswer), tokio::task::JoinError>,
    ) -> Result<(), OwnerError> {
        let (_, answer) = joined.map_err(OwnerError::StageAnswer)?;
        let (task, result) = match answer {
            StartCheckAnswer::Pending { task, result } => (task, result),
            StartCheckAnswer::Held { task, retry, result } => {
                return self.held_check_done(task, retry, result).await;
            }
        };
        let Some(mut pending) = self.shift_tracking.start_checks.pending.remove(&task) else {
            return Ok(());
        };
        if self.shutdown.is_cancelled() {
            return Ok(());
        }
        let records = match result {
            Ok(records) => records,
            Err(failure) => {
                self.remove_start_task_dirs(&task).await;
                super::deliver_answer(pending.reply, Err(failure));
                return Ok(());
            }
        };
        if let Some(refusal) = records.iter().find(|record| {
            let config = self.parts.settings.config_for(&pending.request.repo);
            record.outcome != StageCheckOutcome::Passed
                && !config.repo(&pending.request.repo).is_some_and(|repo| {
                    repo.stages()
                        .checks(StageName::BeforeTaskStarts)
                        .iter()
                        .any(|check| check.name() == &record.check && check.wait())
                })
        }) {
            let failure = self.start_check_refusal(refusal).await;
            self.remove_start_task_dirs(&task).await;
            super::deliver_answer(pending.reply, Err(failure));
            return Ok(());
        }
        let hold = if let Some(first) = records
            .iter()
            .find(|record| record.outcome != StageCheckOutcome::Passed)
        {
            let now = Timestamp::now(&self.parts.clock)?;
            let retry = self.retry_minutes(&pending.request.repo);
            let hold = StartHold {
                checks: hold_checks(&records),
                commit: pending.commit.clone(),
                since: now,
                next_try: later(now, retry)?,
            };
            pending.formed.team.record_start_hold(hold);
            Some((first.clone(), retry, now))
        } else {
            None
        };
        let answer = self
            .start_formed_run(
                &pending.request,
                pending.formed,
                Some(pending.commit),
                pending.produced_origin,
            )
            .await?;
        if let Ok(Reply::Started { team, .. }) = &answer
            && let Some((record, retry, now)) = hold
        {
            self.notify_start_waits(team, &record, retry, now);
        }
        if answer.is_err() {
            self.remove_start_task_dirs(&task).await;
        }
        super::deliver_answer(pending.reply, answer);
        Ok(())
    }

    /// How often a waiting start of `repo` is tried again.
    fn retry_minutes(&self, repo: &agent_core::config::RepoName) -> Minutes {
        let config = self.parts.settings.config_for(repo);
        config
            .repo(repo)
            .map_or_else(|| Stages::default().retry(), |repo| repo.stages().retry())
    }

    /// Tells the human that `team` waits for `record` before it starts.
    fn notify_start_waits(&self, team: &TeamId, record: &StageCheckRecord, retry: Minutes, now: Timestamp) {
        let lead = match self.lead_of(team) {
            Ok(lead) => lead,
            Err(error) => {
                tracing::error!(
                    event = LogEvent::NotificationFailed.as_str(),
                    team = %team,
                    error = %error_chain(&error),
                    "the human cannot be told that the team waits to start"
                );
                return;
            }
        };
        let values = Variables::new()
            .with("team", team.as_str())
            .and_then(|v| v.with("check", record.check.as_str()))
            .and_then(|v| v.with("outcome", record.outcome.as_str()))
            .and_then(|v| v.with("commit", record.commit.as_str()))
            .and_then(|v| v.with("minutes", retry.whole_minutes().to_string()))
            .and_then(|v| v.with("log", record.log.as_path().display().to_string()));
        self.tell_human_notice(AutopilotNotice::StartWaits, values, &lead, now, |v, c| {
            let text = self.parts.team_texts.render(TeamPrompt::NoticeStartWaits, v)?;
            Ok(layout_notification(AutopilotNotice::StartWaits.kind(), c, &text)?)
        });
    }

    /// Queues the next try of every held team whose `next_try` has come.
    pub(super) async fn retry_held_starts(&mut self) -> Result<(), OwnerError> {
        let now = Timestamp::now(&self.parts.clock)?;
        let due: Vec<TeamId> = self
            .parts
            .state
            .teams()
            .iter()
            .filter(|team| {
                team.start_hold().is_some_and(|hold| hold.next_try <= now)
                    && !self.shift_tracking.start_checks.retrying.contains(team.id())
                    && team
                        .crew()
                        .roster()
                        .iter()
                        .any(|(_, member)| member.status() == TaskStatus::Queued)
            })
            .map(|team| team.id().clone())
            .collect();
        for team in due {
            if self.shutdown.is_cancelled() {
                break;
            }
            self.retry_held_team(&team, now).await?;
        }
        Ok(())
    }

    /// Queues the `before_task_starts` checks of `team` again on the server's base tip.
    async fn retry_held_team(&mut self, team: &TeamId, now: Timestamp) -> Result<(), OwnerError> {
        let Some((repo, hold)) = self
            .parts
            .state
            .team(team)
            .and_then(|found| found.start_hold().cloned().map(|hold| (found.repo().clone(), hold)))
        else {
            return Ok(());
        };
        let lead = match self.lead_of(team) {
            Ok(lead) => lead,
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::TeamNotStarted.as_str(),
                    team = %team,
                    error = %error_chain(&error),
                    "the retry of a held team's start checks found no lead of the team: the checks are not run, and the hold is tried again after retry_minutes"
                );
                return self.delay_hold(team, hold, now).await;
            }
        };
        let checks = self.config_for_team(team).repo(&repo).map_or_else(Vec::new, |repo| {
            repo.stages().checks(StageName::BeforeTaskStarts).to_vec()
        });
        if checks.is_empty() {
            if let Some(mut found) = self.parts.state.team_mut(team) {
                found.record_start_hold(None);
            }
            self.save().await?;
            self.publish_summary(now, team);
            self.look_at(team);
            return Ok(());
        }
        let Some(queue) = self.gate.clone() else {
            tracing::warn!(
                event = LogEvent::GateCannotStart.as_str(),
                team = %team,
                task = %lead.task,
                stage = StageName::BeforeTaskStarts.as_str(),
                reason = "the daemon runs without a gate service",
                "a held team's checks are not queued: they wait"
            );
            return self.delay_hold(team, hold, now).await;
        };
        self.queue_held_retry(team, lead, hold, checks, queue, now).await
    }

    /// Queues the `before_task_starts` checks of a held `team` on the server's base tip, for its lead task.
    async fn queue_held_retry(
        &mut self,
        team: &TeamId,
        lead: Lead,
        hold: StartHold,
        checks: Vec<StageCheck>,
        queue: crate::daemon::gate::GateQueue,
        now: Timestamp,
    ) -> Result<(), OwnerError> {
        let Some(source) = self.stage_source(team, &lead, StageName::BeforeTaskStarts).await else {
            return self.delay_hold(team, hold, now).await;
        };
        let Some(commit) = self.held_base_tip(team, &lead, &source).await else {
            return self.delay_hold(team, hold, now).await;
        };
        let checks = checks.iter().filter_map(StageCheckJob::from_check).collect();
        let (reply, answer) = oneshot::channel();
        let job = StageJob {
            task: lead.task.clone(),
            team: team.clone(),
            source,
            stage: StageName::BeforeTaskStarts,
            commit: commit.clone(),
            checks,
            again: RunAgain::Failed,
            cancel: self.shutdown.child_token(),
            reply,
            round: None,
            ticket: None,
        };
        if let Err(refused) = queue.enqueue_stage(job) {
            let reason = match refused {
                StageNotQueued::Full => "the stage queue is full",
                StageNotQueued::Stopped => "the daemon is shutting down",
                StageNotQueued::Unavailable => "the gate service has no stage lane",
            };
            tracing::warn!(
                event = LogEvent::GateCannotStart.as_str(),
                team = %team,
                task = %lead.task,
                stage = StageName::BeforeTaskStarts.as_str(),
                reason,
                "a held team's checks are not queued: they wait"
            );
            if matches!(refused, StageNotQueued::Stopped) {
                // A stopping daemon keeps the hold as it is: the next daemon tries again at the same next try.
                return Ok(());
            }
            return self.delay_hold(team, hold, now).await;
        }
        self.shift_tracking.start_checks.retrying.insert(team.clone());
        let held_team = team.clone();
        let task = lead.task;
        self.shift_tracking.start_checks.answers.spawn(async move {
            let result = match answer.await {
                Ok(result) => result,
                Err(error) => Err(Failure {
                    kind: FailureKind::Internal,
                    message: format!("the stage service ended without an answer: {error}"),
                }),
            };
            StartCheckAnswer::Held {
                task,
                retry: HeldCheck {
                    team: held_team,
                    commit,
                },
                result,
            }
        });
        Ok(())
    }

    /// The server's base tip of `lead`'s repository, read from `source`; a failed read is logged and gives `None`.
    async fn held_base_tip(&self, team: &TeamId, lead: &Lead, source: &AbsolutePath) -> Option<CommitId> {
        let identity = CommitIdentity::for_agent(self.parts.settings.config.git(), &lead.agent);
        let git = self.git_for_checkout(source, identity);
        let base = match self.base_branch(&lead.repo) {
            Ok(base) => base,
            Err(error) => return warn_held_git(team, lead, &error, "cannot read the base branch of a held team"),
        };
        match self.base_tip(&lead.repo, &git, &base).await {
            Ok(commit) => Some(commit),
            Err(error) => warn_held_git(team, lead, &error, "cannot read the server's base tip of a held team"),
        }
    }

    /// Moves a held team's next try by `retry_minutes` from `now`.
    async fn delay_hold(&mut self, team: &TeamId, mut hold: StartHold, now: Timestamp) -> Result<(), OwnerError> {
        let Some(found) = self.parts.state.team(team) else {
            return Ok(());
        };
        hold.next_try = later(now, self.retry_minutes(found.repo()))?;
        if let Some(mut found) = self.parts.state.team_mut(team) {
            found.record_start_hold(hold);
        }
        self.save().await?;
        self.publish_summary(now, team);
        self.look_at(team);
        Ok(())
    }

    /// Finishes the retry of a held team's `before_task_starts` checks: removes the hold when every check passed, or
    /// moves its next try when one failed.
    async fn held_check_done(
        &mut self,
        task: TaskId,
        retry: HeldCheck,
        result: Result<Vec<StageCheckRecord>, Failure>,
    ) -> Result<(), OwnerError> {
        let HeldCheck { team, commit } = retry;
        self.shift_tracking.start_checks.retrying.remove(&team);
        if self.shutdown.is_cancelled() {
            return Ok(());
        }
        let Some(mut hold) = self.parts.state.team(&team).and_then(|team| team.start_hold().cloned()) else {
            return Ok(());
        };
        let now = Timestamp::now(&self.parts.clock)?;
        let records = match result {
            Ok(records) if !records.is_empty() => records,
            Ok(_) => {
                warn_hold_retry(&team, &task, "no records", "the retry returned no records; checks wait");
                return self.delay_hold(&team, hold, now).await;
            }
            Err(failure) => {
                warn_hold_retry(&team, &task, &failure.message, "the retry failed; checks wait");
                return self.delay_hold(&team, hold, now).await;
            }
        };
        // The commit is the one the records judged: a retry that returned none keeps the commit it held for.
        hold.commit = commit;
        let checks = hold_checks(&records);
        if checks.is_empty() {
            if let Some(mut found) = self.parts.state.team_mut(&team) {
                found.record_start_hold(None);
            }
            self.save().await?;
            self.publish_summary(now, &team);
            self.look_at(&team);
            return Ok(());
        }
        hold.checks = checks;
        self.delay_hold(&team, hold, now).await
    }

    /// The refusal of a failed or timed-out `before_task_starts` check, quoting the last lines of its log.
    async fn start_check_refusal(&self, record: &StageCheckRecord) -> Failure {
        let tail = match read_log_tail(record.log.as_path()).await {
            Ok(tail) => tail,
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::DaemonTaskFailed.as_str(),
                    operation = "start_check_refusal_log",
                    path = %record.log.as_path().display(),
                    error = %error,
                    "the log of a failed start check cannot be read; its refusal has no output"
                );
                format!("(the log {} cannot be read: {error})", record.log.as_path().display())
            }
        };
        let short: String = record.commit.as_str().chars().take(7).collect();
        let exit = match record.exit_code {
            Some(code) => format!(" (exit {code})"),
            None => String::new(),
        };
        Failure {
            kind: FailureKind::Refused,
            message: format!(
                "check {} of {} {} on {short}{exit}: {tail}",
                record.check.as_str(),
                record.stage.as_str(),
                record.outcome.as_str(),
            ),
        }
    }

    /// Removes the task's `records/<task>/` and `tasks/<task>/` directories made by a start check whose run is refused.
    async fn remove_start_task_dirs(&self, task: &TaskId) {
        let home = self.parts.store.home();
        for dir in [home.records_dir(task), home.task_dir(task)] {
            match tokio::fs::remove_dir_all(&dir).await {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => tracing::error!(
                    event = LogEvent::DaemonTaskFailed.as_str(),
                    operation = "start_check_cleanup",
                    task = %task,
                    path = %dir.display(),
                    error = %error,
                    "a directory of a refused start cannot be removed"
                ),
            }
        }
    }

    /// Starts the formed team and answers the request, from `start` when the start checks verified that commit, or from
    /// the base branch's current tip otherwise.
    async fn start_formed_run(
        &mut self,
        request: &RunRequest,
        formed: Formed,
        start: Option<CommitId>,
        produced_origin: Option<super::rounds::ProducedStartOrigin>,
    ) -> Result<Result<Reply, Failure>, OwnerError> {
        let shared = shared_agents(&formed.team, self.parts.state.teams());
        let team_span = tracing::debug_span!("team", team = %formed.team.id());
        // The team goes into a copy of the state first: a team the state refuses leaves nothing behind, and the state the
        // owner holds changes only once the copy is saved.
        let mut next = self.parts.state.clone();
        if let Err(error) = next.insert_team(formed.team.clone()) {
            log_not_started(formed.team.id(), &error_chain(&error), "the state refuses the new team");
            return Ok(Err(internal(&format!(
                "the new team does not fit the state: {}",
                error_chain(&error)
            ))));
        }
        // The source team keeps the key of the follow-up in the same save as the new team: a restart does not start the
        // follow-up again, also after its team is removed. A source that is gone keeps no mark, and nothing restarts it.
        if let Some(key) = formed.team.follow_up_key().cloned()
            && let Some(mut source) = next.team_mut(&key.source)
        {
            source.record_follow_up_started(key);
        }
        if let Err(failure) = self
            .make_workspaces(request, &formed, start.as_ref())
            .instrument(team_span.clone())
            .await
        {
            return Ok(Err(failure));
        }
        if let Some(bus_team) = &formed.bus
            && let Err(error) = self.parts.bus.team_create(bus_team).instrument(team_span.clone()).await
        {
            tracing::warn!(
                event = LogEvent::BusDown.as_str(),
                team = %formed.team.id(),
                error = %error_chain(&error),
                "the team cannot be created on the bus"
            );
            self.remove_workspaces(request, &formed.workspaces)
                .instrument(team_span.clone())
                .await;
            return Ok(Err(Failure {
                kind: FailureKind::Internal,
                message: format!("cannot create the team on the agentbus: {}", error_chain(&error)),
            }));
        }
        let team = &formed.team;
        let id = team.id().clone();
        let tasks: Vec<TaskId> = team
            .crew()
            .roster()
            .into_iter()
            .map(|(_, member)| member.task().clone())
            .collect();
        let started = match started_events(team) {
            Ok(started) => started,
            Err(error) => {
                log_not_started(
                    &id,
                    &error_chain(&error),
                    "the events of the new team cannot be made: the team is not started",
                );
                self.undo_start(request, &formed).instrument(team_span.clone()).await;
                return Ok(Err(internal(&format!(
                    "the new team has no round for an item it started: {}",
                    error_chain(&error)
                ))));
            }
        };
        if let Err(failure) = self.reserve_produced_list_team(produced_origin.as_ref(), &id).await {
            self.undo_start(request, &formed).instrument(team_span.clone()).await;
            return Ok(Err(failure));
        }
        if let Err(error) = self.parts.store.save(&next).await {
            tracing::error!(
                event = LogEvent::StateSaveFailed.as_str(),
                team = %id,
                error = %error_chain(&error),
                "the state with the new team cannot be saved: the team is not started"
            );
            self.undo_start(request, &formed).instrument(team_span.clone()).await;
            return Ok(Err(internal(&format!(
                "cannot save the state with the new team: {}",
                error_chain(&error)
            ))));
        }
        self.parts.state = next;
        log_initial_lifecycle(&formed);
        self.record_team_start(request, &id);
        self.publish_team_started(&id, &tasks, started)?;
        Ok(Ok(Reply::Started {
            team: id,
            tasks,
            shared,
        }))
    }

    /// Publishes the initial events and logs when a team starts.
    fn publish_team_started(
        &mut self,
        id: &TeamId,
        tasks: &[TaskId],
        started: Vec<EventKind>,
    ) -> Result<(), OwnerError> {
        let now = Timestamp::now(&self.parts.clock)?;
        self.publish(now, EventKind::TeamStarted { team: id.clone() });
        for event in started {
            self.publish(now, event);
        }
        self.publish_summary(now, id);
        tracing::info!(
            event = LogEvent::TeamChanged.as_str(),
            team = %id,
            change = "started",
            tasks = tasks.len(),
            "a team is started"
        );
        self.look_at(id);
        Ok(())
    }

    /// Fetches and checks the base before creating any team, task directory or worktree.
    async fn preflight_base(&self, request: &RunRequest, formed: &mut Formed) -> Result<(), Failure> {
        let Some(lead) = formed.workspaces.first() else {
            return Err(internal("the team has no task"));
        };
        let git = checkout_git(&self.task_git, &self.parts.settings.config, request, &lead.agent);
        let evidence = git.unpushed_base(&formed.base).await.map_err(|error| Failure {
            kind: FailureKind::Refused,
            message: format!("cannot fetch or compare base {}: {}", formed.base, error_chain(&error)),
        })?;
        if let Some(base) = evidence {
            if !request.allow_unpushed_base {
                return Err(Failure {
                    kind: FailureKind::Refused,
                    message: format!(
                        "base branch {} has {} commits absent from origin/{}; first: {:.7} — {}. Push them, or start again after git reset --hard origin/{}; alternatively pass --allow-unpushed-base to retain this evidence in every pull request",
                        base.branch,
                        base.count,
                        base.branch,
                        base.first.as_str(),
                        base.subject,
                        base.branch
                    ),
                });
            }
            formed.team.record_unpushed_base(base);
        }
        Ok(())
    }

    /// Makes the worktree of every task of `formed`, from the checkout of the request; when one cannot be made, those
    /// that were are removed again. With `start`, every worktree starts from that checked commit; otherwise from the
    /// current tip of the base branch.
    async fn make_workspaces(
        &self,
        request: &RunRequest,
        formed: &Formed,
        start: Option<&CommitId>,
    ) -> Result<(), Failure> {
        let Some(lead) = formed.workspaces.first() else {
            return Err(internal("the team has no task"));
        };
        let git = checkout_git(&self.task_git, &self.parts.settings.config, request, &lead.agent);
        let start = if let Some(commit) = start {
            Revision::Commit(commit.clone())
        } else {
            self.checkout_base_tip(request, formed).await?;
            Revision::Branch(formed.base.clone())
        };
        let mut made: Vec<Workspace> = Vec::new();
        for workspace in &formed.workspaces {
            let branch = WorktreeBranch::New {
                branch: workspace.branch.clone(),
                start: start.clone(),
            };
            if let Err(error) = git
                .worktree_add(&workspace.path, &branch)
                .instrument(tracing::debug_span!("workspace", task = %workspace.task))
                .await
            {
                self.remove_workspaces(request, &made).await;
                return Err(git_failure(
                    &format!("cannot make the worktree of task {}", workspace.task),
                    &error,
                ));
            }
            crate::bus_identity::record_created(self.parts.store.home(), workspace.path.as_path());
            made.push(workspace.clone());
        }
        // The file is shared by every worktree of the repository: once is enough, before any run could commit a plan.
        let plan = [format!("/{PLAN_FILE}")];
        if let Err(error) = keep_out_of_git_with_git(&git, &plan).await {
            self.remove_workspaces(request, &made).await;
            return Err(internal(&format!(
                "cannot keep the plan of the tasks out of git: {}",
                error_chain(&error)
            )));
        }
        Ok(())
    }

    /// Removes what was made for the team of `formed`, which cannot be started: its worktrees and branches, and its team
    /// on the bus, which is marked done because the bus keeps its teams.
    async fn undo_start(&self, request: &RunRequest, formed: &Formed) {
        self.remove_workspaces(request, &formed.workspaces).await;
        if formed.bus.is_some()
            && let Err(error) = self.parts.bus.team_done(formed.team.id()).await
        {
            // A refusal that is being returned already: a bus team that cannot be closed is told, and left for the human.
            tracing::warn!(
                event = LogEvent::BusDown.as_str(),
                team = %formed.team.id(),
                error = %error_chain(&error),
                "the bus team of a refused team cannot be closed"
            );
        }
    }

    /// Removes worktrees and their branches that a request made and cannot use.
    async fn remove_workspaces(&self, request: &RunRequest, made: &[Workspace]) {
        let Some(lead) = made.first() else {
            return;
        };
        let git = checkout_git(&self.task_git, &self.parts.settings.config, request, &lead.agent);
        for workspace in made {
            let span = tracing::debug_span!("workspace", task = %workspace.task);
            // A refusal that is being returned already: what cannot be removed is told, and left for the human.
            if let Err(error) = git
                .worktree_remove(&workspace.path, RemoveMode::Force)
                .instrument(span.clone())
                .await
            {
                tracing::warn!(
                    event = LogEvent::GitCallFailed.as_str(),
                    task = %workspace.task,
                    error = %error_chain(&error),
                    "a worktree of a refused team cannot be removed"
                );
            }
            if let Err(error) = git
                .branch_delete(&workspace.branch, DeleteMode::Force)
                .instrument(span)
                .await
            {
                tracing::warn!(
                    event = LogEvent::GitCallFailed.as_str(),
                    task = %workspace.task,
                    error = %error_chain(&error),
                    "a branch of a refused team cannot be removed"
                );
            }
        }
    }

    // ---- looking at teams -----------------------------------------------------------------------------------

    /// Wants to look at `team` at the next turn of the loop.
    pub(super) fn look_at(&mut self, team: &TeamId) {
        self.looks.insert(team.clone());
    }

    /// Wants to look at every team that is not closed.
    pub(super) fn look_at_every_team(&mut self) {
        let open: Vec<TeamId> = self
            .parts
            .state
            .teams()
            .iter()
            .map(|team| team.id().clone())
            .filter(|team| !self.closed.contains(team))
            .collect();
        for team in open {
            self.look_at(&team);
        }
    }

    /// Takes the teams that are finished and closed already, at the start, for closed: the human was told.
    pub(super) fn remember_closed_teams(&mut self) {
        self.closed = self
            .parts
            .state
            .teams()
            .iter()
            .filter(|team| {
                is_finished(team)
                    && closing_transitions(team).is_empty()
                    && matches!(team.acceptance(), None | Some(Acceptance::Accepted { .. }))
            })
            .map(|team| team.id().clone())
            .collect();
    }

    /// What the bus is told and what the teams that were wanted need.
    ///
    /// The base commits read from the server are kept for this one pass only: the memo is open while the pass runs and
    /// closed on every way out, so the owner's other paths read the server every time.
    ///
    /// # Errors
    /// [`OwnerError`] when the state cannot be saved or is found inconsistent.
    pub(super) async fn team_life(&mut self) -> Result<(), OwnerError> {
        self.base_tips.open();
        let result = self.team_life_pass().await;
        self.base_tips.close();
        result
    }

    /// One pass of [`Owner::team_life`]: the bus, the looks at the teams, and the pool requests.
    ///
    /// # Errors
    /// [`OwnerError`] when the state cannot be saved or is found inconsistent.
    async fn team_life_pass(&mut self) -> Result<(), OwnerError> {
        // The steps of a round call GitHub, which a stopping daemon does not wait for: the teams stay in `looks`.
        if self.shutdown.is_cancelled() {
            return Ok(());
        }
        self.retry_owned_recovery().await?;
        self.brief_leads().await;
        self.queue_busy_handover_notices().await?;
        self.queue_owed_share_answers();
        self.flush_outbox().await?;
        self.deliver_due_reminders().await;
        self.tell_human_messages().await?;
        self.drop_closed_waits();
        self.refresh_merge_queue();
        if !self.looks.is_empty() {
            self.observe_open_requests().await?;
        }
        let looks = std::mem::take(&mut self.looks);
        let mut looks = looks.into_iter();
        while let Some(team) = looks.next() {
            if self.shutdown.is_cancelled() {
                self.looks.insert(team);
                self.looks.extend(looks);
                return Ok(());
            }
            self.look_after(&team).await?;
        }
        Box::pin(self.serve_pool_requests()).await?;
        Ok(())
    }

    /// One look at `team`.
    pub(super) async fn look_after(&mut self, team: &TeamId) -> Result<(), OwnerError> {
        if self.closed.contains(team) || self.parts.state.team(team).is_none() {
            return Ok(());
        }
        let span = tracing::error_span!("team", team = %team);
        Box::pin(async {
            self.resume_split_proposals(team).await?;
            let mut look = Look::default();
            self.reconcile_bus(team, &mut look).await?;
            self.requeue_underqualified(team, &mut look)?;
            self.pull_requests(team, &mut look).await?;
            self.assign_items(team, &mut look).await?;
            self.look_at_shares(team, &mut look).await?;
            self.refresh_tier_waits(team, &mut look)?;
            self.ask_tier_waits(team).await?;
            self.settle_worker_results(team).await?;
            self.look_at_worker_steps(team).await?;
            self.serve_requests(team, &mut look).await?;
            self.ask_deferred_after_merge_for_team(team).await?;
            self.ask_deferred_produced_list_for_team(team).await?;
            self.close_if_finished(team, &mut look).await?;
            let waits = self.observe_round_waits(team);
            self.wake_nothing_rounds(team, &waits).await?;
            self.stop_all_runs_outside_rounds(team).await?;
            for task in self.tasks_with_a_run(team) {
                self.look_for_commits(&task).await;
                self.remind_to_commit(&task).await;
                self.remind_of_context(&task).await;
                self.cut_overdue_round(&task);
            }
            self.cut_overdue_workers(team);
            self.look_at_jobs(team).await;
            if look.changed {
                self.parts.state.record_activities(Timestamp::now(&self.parts.clock)?);
                self.save().await?;
                let now = Timestamp::now(&self.parts.clock)?;
                for event in look.events {
                    self.publish(now, event);
                }
                self.publish_summary(now, team);
            }
            if self.closed.contains(team) {
                self.cleanup_merged_worktrees(team).await;
            }
            Ok(())
        })
        .instrument(span)
        .await
    }

    /// Tells the subscribers the team's summary as it is.
    pub(super) fn publish_summary(&self, at: Timestamp, team: &TeamId) {
        if let Some(found) = self.parts.state.team(team) {
            self.publish(
                at,
                EventKind::TeamUpdated {
                    summary: Box::new(self.described(found)),
                },
            );
        }
    }

    // ---- the bus --------------------------------------------------------------------------------------------

    /// Does what is waiting for the bus, oldest first; stops at the first thing the bus does not take.
    pub(super) async fn flush_outbox(&mut self) -> Result<(), OwnerError> {
        while let Some(next) = self.outbox.front().cloned() {
            let carried = match self.carry_out(&next).await {
                Ok(done) => done,
                Err(error) if matches!(&next.job, BusJob::BusyHandOver { .. }) => {
                    if let BusJob::BusyHandOver { task, item } = &next.job {
                        tracing::warn!(
                            event = LogEvent::BusDown.as_str(),
                            team = %next.team,
                            task = %task,
                            item = %item,
                            error = %error_chain(&error),
                            "a busy hand-over notice can no longer be rendered and is settled"
                        );
                    }
                    Ok(())
                }
                Err(error) => return Err(error),
            };
            match carried {
                Ok(()) => {
                    self.outbox.pop_front();
                    self.note_carried(&next);
                    if let BusJob::ShareAnswer { share, .. } = &next.job {
                        self.settle_owed_share_answer(&next.team, *share).await?;
                    }
                    // The lead was told of a member's work: nothing is owed to it any more.
                    if let BusJob::Tell {
                        notice: BusNotice::LeadTakesWork(work),
                        ..
                    } = &next.job
                    {
                        self.leads_being_told.remove(&work.task);
                        self.parts.state.lead_told(&work.task)?;
                        self.save().await?;
                    }
                    if let BusJob::BusyHandOver { task, .. } = &next.job {
                        let more = self
                            .outbox
                            .iter()
                            .any(|other| matches!(&other.job, BusJob::BusyHandOver { task: same, .. } if same == task));
                        if !more {
                            self.parts.state.busy_notice_told(task)?;
                            self.save().await?;
                        }
                    }
                }
                // What the bus refuses for good would block everything behind it for ever: it is dropped, once told.
                Err(error) if !is_transient(&error) => {
                    tracing::warn!(
                        event = LogEvent::BusDown.as_str(),
                        team = %next.team,
                        error = %error_chain(&error),
                        job = ?next.job,
                        "the bus refuses a request for good: it is dropped"
                    );
                    self.outbox.pop_front();
                    // The bus refuses the chat for good: the answer is settled, as the bus will never take it.
                    if let BusJob::ShareAnswer { share, .. } = &next.job {
                        self.settle_owed_share_answer(&next.team, *share).await?;
                    }
                    if let BusJob::BusyHandOver { task, .. } = &next.job {
                        let more = self
                            .outbox
                            .iter()
                            .any(|other| matches!(&other.job, BusJob::BusyHandOver { task: same, .. } if same == task));
                        if !more {
                            self.parts.state.busy_notice_told(task)?;
                            self.save().await?;
                        }
                    }
                }
                Err(error) => {
                    tracing::warn!(
                        event = LogEvent::BusDown.as_str(),
                        team = %next.team,
                        error = %error_chain(&error),
                        "the bus does not answer: what is waiting for it is tried again at the next look"
                    );
                    break;
                }
            }
        }
        Ok(())
    }

    /// The solo task that `agent` has in `team`; none when the team has a coordinator, so that its members are on the bus.
    fn solo_task_of(&self, team: &TeamId, agent: &AgentName) -> Option<TaskId> {
        let found = self.parts.state.team(team)?;
        if found.crew().coordinator().is_some() {
            return None;
        }
        found
            .crew()
            .roster()
            .into_iter()
            .find(|(_, member)| member.agent().name() == agent.as_str())
            .map(|(_, member)| member.task().clone())
    }

    /// Notes that a notice carried out by [`Owner::carry_out`] went to a solo task, so that a waiting one is woken to read
    /// it; any other job leaves nothing to note.
    pub(super) fn note_carried(&mut self, outbound: &Outbound) {
        let BusJob::Tell { to, .. } = &outbound.job else {
            return;
        };
        if let Some(task) = self.solo_task_of(&outbound.team, to) {
            self.note_message_to(&task);
        }
    }

    /// Does one thing on the bus. The outer error is the daemon's own, the inner one the bus's.
    pub(super) async fn carry_out(&self, outbound: &Outbound) -> Result<Result<(), AgentBusError>, OwnerError> {
        let bus = &self.parts.bus;
        Ok(match &outbound.job {
            BusJob::Tell { to, notice } => {
                let publication = self
                    .parts
                    .state
                    .team(&outbound.team)
                    .map_or(PublicationMode::Integration, Team::publication);
                let message = match publication {
                    PublicationMode::Integration => render_notice(&self.parts.team_texts, notice)?,
                    PublicationMode::PerItem => {
                        render_notice_with_publication(&self.parts.team_texts, notice, publication)?
                    }
                };
                let from: AgentName = BUS_SENDER.parse()?;
                // A solo task is on no team of the bus, which would refuse the notice for good.
                let to = match self.solo_task_of(&outbound.team, to) {
                    Some(task) => Recipient::Task {
                        agent: to.clone(),
                        task,
                    },
                    None => Recipient::Member {
                        agent: to.clone(),
                        team: outbound.team.clone(),
                    },
                };
                bus.send(&from, &to, &message).await.map(drop)
            }
            BusJob::Chat { to, text } | BusJob::ShareAnswer { to, text, .. } => {
                let from: AgentName = BUS_SENDER.parse()?;
                let to = Recipient::Member {
                    agent: to.clone(),
                    team: outbound.team.clone(),
                };
                bus.send(&from, &to, &Outgoing::Chat { text: text.clone() })
                    .await
                    .map(drop)
            }
            BusJob::BusyHandOver { task, item } => {
                let text = self.busy_handover_text(task, *item)?;
                let from: AgentName = BUS_SENDER.parse()?;
                let to = Recipient::Team(outbound.team.clone());
                bus.send(&from, &to, &Outgoing::Chat { text }).await.map(drop)
            }
            BusJob::Answer { request, update } => bus.helper_set(*request, update).await,
            BusJob::Finish => bus.team_done(&outbound.team).await,
            BusJob::SoloBecameTeam { text } => {
                let from: AgentName = BUS_SENDER.parse()?;
                let to = Recipient::Team(outbound.team.clone());
                bus.send(&from, &to, &Outgoing::Chat { text: text.clone() })
                    .await
                    .map(drop)
            }
        })
    }

    /// Settles a completed wake before its waiting status is saved, even when shutdown skips the next team look.
    /// Unread work remains on the bus for normal reconciliation; this never queues a run or takes a round step.
    ///
    /// # Errors
    /// [`OwnerError`] when a member's name is invalid. Bus failures retain the delivery for a later look.
    pub(super) async fn settle_finished_wake(&mut self, task: &TaskId, team_id: &TeamId) -> Result<(), OwnerError> {
        if self.parts.state.wake_delivery(task).is_none() {
            return Ok(());
        }
        let Some(team) = self.parts.state.team(team_id) else {
            return Ok(());
        };
        if team.crew().coordinator().is_none() {
            return Ok(());
        }
        let on_bus = match self.parts.bus.team_get(team_id).await {
            Ok(on_bus) => on_bus,
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::BusDown.as_str(),
                    team = %team_id,
                    task = %task,
                    error = %error_chain(&error),
                    "the completed wake cannot be checked on the bus: its delivery is retained"
                );
                return Ok(());
            }
        };
        // Use the ordinary reconciliation rules, including final exclusion, but only settle this task's sleep.
        let plan = reconcile(team, &on_bus)?;
        for (member, state) in plan.set {
            if state != MemberState::Sleeping || self.task_on_bus(team_id, &member).as_ref() != Some(task) {
                continue;
            }
            match self.parts.bus.team_set(team_id, &member, state).await {
                Ok(Woken::No) => self.wake_settled(task, &mut Look::default()),
                Ok(Woken::Message | Woken::Board) => {}
                Err(error) => tracing::warn!(
                    event = LogEvent::BusDown.as_str(),
                    team = %team_id,
                    task = %task,
                    error = %error_chain(&error),
                    "the completed wake cannot be settled on the bus: its delivery is retained"
                ),
            }
        }
        // finish saves the delivery together with the run's final status.
        Ok(())
    }

    /// Makes the members' states on the bus those their tasks have, and starts the tasks of the members the bus woke.
    async fn reconcile_bus(&mut self, team_id: &TeamId, look: &mut Look) -> Result<(), OwnerError> {
        Box::pin(self.sync_shift_bus(team_id)).await?;
        let Some(team) = self.parts.state.team(team_id) else {
            return Ok(());
        };
        if team.crew().coordinator().is_none() {
            return self.wake_solo_for_messages(team_id, look).await;
        }
        let on_bus = match self.parts.bus.team_get(team_id).await {
            Ok(on_bus) => on_bus,
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::BusDown.as_str(),
                    team = %team_id,
                    error = %error_chain(&error),
                    "the team cannot be read from the bus: it is tried again at the next look"
                );
                return Ok(());
            }
        };
        let plan = reconcile(team, &on_bus)?;
        let mut held = Vec::new();
        for task in plan.wake {
            if self.wake_member(team_id, &task, look).await? == Wake::Held {
                held.push(task);
            }
        }
        for (member, state) in plan.set {
            // A member that is not woken stays as the bus has it, woken: it is not made active, and not woken again at the
            // next look.
            if state == MemberState::Active
                && held
                    .iter()
                    .any(|task| self.task_on_bus(team_id, &member).as_ref() == Some(task))
            {
                continue;
            }
            match self.parts.bus.team_set(team_id, &member, state).await {
                // A member that went to sleep while something waits for it is woken at once.
                Ok(Woken::Message | Woken::Board) if state == MemberState::Sleeping => {
                    if let Some(task) = self.task_on_bus(team_id, &member) {
                        self.wake_member(team_id, &task, look).await?;
                    }
                }
                // A member that went to sleep with nothing waiting read what woke it.
                Ok(Woken::No) if state == MemberState::Sleeping => {
                    if let Some(task) = self.task_on_bus(team_id, &member) {
                        self.wake_settled(&task, look);
                    }
                }
                Ok(Woken::Message | Woken::Board | Woken::No) => {}
                Err(error) => {
                    tracing::warn!(
                        event = LogEvent::BusDown.as_str(),
                        team = %team_id,
                        %member,
                        error = %error_chain(&error),
                        "the state of a member cannot be set on the bus: it is tried again at the next look"
                    );
                    break;
                }
            }
        }
        Ok(())
    }

    /// The task held by the current member that the bus of `team` knows as `agent`.
    fn task_on_bus(&self, team: &TeamId, agent: &AgentName) -> Option<TaskId> {
        self.parts.state.team(team).and_then(|found| {
            found
                .crew()
                .roster()
                .into_iter()
                .find(|(_, member)| member.agent().name() == agent.as_str())
                .map(|(_, member)| member.task().clone())
        })
    }

    /// The task of the member named `agent` in `team`.
    pub(super) fn task_of(&self, team: &TeamId, agent: &AgentName) -> Option<TaskId> {
        self.parts.state.team(team).and_then(|found| {
            found
                .crew()
                .roster()
                .into_iter()
                .find(|(_, member)| member.agent().name() == agent.as_str())
                .map(|(_, member)| member.task().clone())
        })
    }

    /// Queues the task `task` to start with `why`: a waiting task is queued, a task that is about to start
    /// starts with it; a task that is at work is left alone.
    pub(super) fn release(&mut self, task: &TaskId, why: Why, look: &mut Look) -> Result<(), OwnerError> {
        let located = self.locate(task)?;
        let status = self
            .parts
            .state
            .find_task(task)
            .map(|found| found.member.status())
            .ok_or_else(|| OwnerError::LostTask { task: task.clone() })?;
        match status {
            TaskStatus::Waiting => {
                self.move_to(task, &located.team, TaskStatus::Queued, &mut look.events)?;
                look.changed = true;
            }
            // About to start: it starts with its reason.
            TaskStatus::Queued => {}
            TaskStatus::Running
            | TaskStatus::Questions
            | TaskStatus::Paused
            | TaskStatus::Stopped
            | TaskStatus::Failed
            | TaskStatus::Done => return Ok(()),
        }
        self.reasons.insert(task.clone(), why);
        Ok(())
    }

    // ---- items and requests ---------------------------------------------------------------------------------

    /// Detaches a parent assignee when approval raised the first part's required tier.
    fn requeue_underqualified(&mut self, team_id: &TeamId, look: &mut Look) -> Result<(), OwnerError> {
        let team = self
            .parts
            .state
            .team(team_id)
            .ok_or_else(|| OwnerError::LostTeam { team: team_id.clone() })?;
        let items = agent_core::decide::assign::dispatch::underqualified(team);
        for item in items {
            let mut team = self
                .parts
                .state
                .team_mut(team_id)
                .ok_or_else(|| OwnerError::LostTeam { team: team_id.clone() })?;
            team.item_mut(item)
                .ok_or_else(|| OwnerError::LostItem {
                    team: team_id.clone(),
                    item,
                })?
                .advance(ItemPhase::Pending)
                .map_err(|source| OwnerError::Item {
                    team: team_id.clone(),
                    item,
                    source,
                })?;
            look.changed = true;
        }
        Ok(())
    }

    /// Configured replacement participants with their actual tiers, excluding the current team.
    fn split_replacements(&self, team: &agent_core::state::Team) -> Vec<agent_core::state::Participant> {
        let replacement = self.parts.settings.config_for(team.repo()).replacement();
        let crew = team.crew().roster();
        let outside: Vec<_> = replacement
            .agents()
            .iter()
            .filter(|name| {
                !crew.iter().any(|(_, member)| member.agent().name() == name.as_str())
                    && !team
                        .reviewers()
                        .iter()
                        .any(|member| member.agent().name() == name.as_str())
            })
            .filter_map(|name| self.participant_of(name))
            .collect();
        outside
    }

    /// Records absent capability once, retaining the wait through daemon recovery.
    fn refresh_tier_waits(&mut self, team_id: &TeamId, look: &mut Look) -> Result<(), OwnerError> {
        let replacement = self.replacement_settings_of(team_id);
        let found = self
            .parts
            .state
            .team(team_id)
            .ok_or_else(|| OwnerError::LostTeam { team: team_id.clone() })?;
        let outside = self.split_replacements(found);
        let busy = self.agents_in_runs();
        let candidates: Vec<_> = outside
            .iter()
            .map(|agent| agent_core::decide::part::Candidate {
                agent,
                status: TaskStatus::Waiting,
                handed_over: false,
                busy: busy.contains(&agent.name()),
            })
            .collect();
        let mut team = self
            .parts
            .state
            .team_mut(team_id)
            .ok_or_else(|| OwnerError::LostTeam { team: team_id.clone() })?;
        let previous = team.tier_waits().clone();
        let entered = team.refresh_tier_waits_with_candidates(replacement.mode(), replacement.agents(), &candidates);
        look.changed |= previous != *team.tier_waits();
        for (item, tier) in entered {
            tracing::info!(event = LogEvent::TeamChanged.as_str(), kind = "tier_wait", team = %team_id,
                item = %item, required_tier = tier.as_str(),
                "item waits because no crew member meets its required tier");
        }
        Ok(())
    }

    /// Gives the pending items to the members that are free.
    async fn assign_items(&mut self, team_id: &TeamId, look: &mut Look) -> Result<(), OwnerError> {
        let Some(team) = self.parts.state.team(team_id) else {
            return Ok(());
        };
        // Find the crew members the harness stopped for being outside every round: these must
        // be considered for item assignment as if they were Queued.
        let resumed = self.resumed_stopped_members(team).await?;
        // When stopped-by-harness members exist, dispatch on a team clone where they are
        // Queued; the real state is changed only for the assignments that actually happen.
        let team_for_dispatch: Team;
        let dispatch_team: &Team = if resumed.is_empty() {
            team
        } else {
            team_for_dispatch = Self::queue_stopped_members(team, &resumed)?;
            &team_for_dispatch
        };
        // The assignment belongs to the repository the team works on: its rules file holds its own mode.
        let replacement = self.parts.settings.config_for(dispatch_team.repo()).replacement();
        let outside = self.split_replacements(dispatch_team);
        let busy = self.agents_in_runs();
        // An agent its provider refused takes no item until its return: busy for the assignment, as a running one is.
        let now = Timestamp::now(&self.parts.clock)?;
        let refused = self.unavailable_agents_at(now);
        let candidates: Vec<_> = outside
            .iter()
            .map(|agent| agent_core::decide::part::Candidate {
                agent,
                status: TaskStatus::Waiting,
                handed_over: false,
                busy: busy.contains(&agent.name()) || refused.iter().any(|name| name.as_str() == agent.name()),
            })
            .collect();
        let given = assignable_with_candidates(
            dispatch_team,
            replacement.mode(),
            replacement.agents(),
            &candidates,
            &refused,
        )
        .map_err(|source| OwnerError::Assign {
            team: team_id.clone(),
            source,
        })?;
        let repo = dispatch_team.repo().clone();
        for assigned in given {
            let Some(base) = self
                .parts
                .settings
                .config
                .repo(&repo)
                .map(|repo| repo.base_branch.clone())
            else {
                tracing::error!(
                    event = LogEvent::ConfigurationNameMissing.as_str(),
                    team = %team_id,
                    kind = "repo",
                    name = %repo,
                    "the repository of the team is not in the configuration: no item is given out"
                );
                return Ok(());
            };
            if !self.switch_or_warn(team_id, &repo, &assigned, base).await {
                continue;
            }
            let round = self.activate_assignment(team_id, &assigned, look)?;
            look.events.push(EventKind::ItemStatus {
                team: team_id.clone(),
                item: assigned.item,
                round: round.clone(),
                status: ItemStatus::InProgress,
            });
            look.changed = true;
            let span = tracing::error_span!(
                "item_assign",
                team = %team_id,
                rounds = %round,
                task = %assigned.task
            );
            {
                let _entered = span.enter();
                tracing::info!(
                    event = LogEvent::ItemPhaseChanged.as_str(),
                    item = %assigned.item,
                    phase = "in_progress",
                    member = %assigned.agent,
                    "an item is given to a member"
                );
            }
        }
        Ok(())
    }

    /// Prepares an assignment-only team copy without changing the saved stopped members.
    fn queue_stopped_members(team: &Team, resumed: &BTreeSet<TaskId>) -> Result<Team, OwnerError> {
        let mut queued = team.clone();
        for task in resumed {
            if let Some((_, mut member)) = queued.find_mut(task) {
                member
                    .transition(TaskStatus::Queued)
                    .map_err(|source| OwnerError::Status {
                        task: task.clone(),
                        source,
                    })?;
            }
        }
        Ok(queued)
    }

    /// The tasks of crew members the harness stopped for being outside every round.
    async fn resumed_stopped_members(&self, team: &Team) -> Result<BTreeSet<TaskId>, OwnerError> {
        let mut resumed = BTreeSet::new();
        for (role, member) in team.crew().roster() {
            if !matches!(role, Role::Member | Role::Solo) || member.status() != TaskStatus::Stopped {
                continue;
            }
            // The human's stop whose record stayed: it is a lasting stop, whatever the record says.
            if self.parts.state.lasting_stop(member.task()) {
                continue;
            }
            // One unreadable record must not fail every look of the team: that member is not resumed.
            match self.outside_round_notice_claimed(member.task()).await {
                Ok(true) => {
                    resumed.insert(member.task().clone());
                }
                Ok(false) => {}
                Err(error) => tracing::warn!(
                    event = LogEvent::RunOutsideRound.as_str(),
                    task = %member.task(),
                    error = %agent_runtime::process::error_chain(&error),
                    "the outside-round notice of a stopped member cannot be read: it is not resumed"
                ),
            }
        }
        Ok(resumed)
    }

    /// Commits the holder, item and round together before a queued task can start.
    fn activate_assignment(
        &mut self,
        team_id: &TeamId,
        assigned: &Assigned,
        look: &mut Look,
    ) -> Result<agent_core::ids::RoundId, OwnerError> {
        let previous = self.parts.state.clone();
        let mut pending = Look::default();
        // No await or persistence occurs inside this transaction. A failed transition
        // restores the holder and queue along with the item and its round.
        let activated = (|| {
            let now = Timestamp::now(&self.parts.clock)?;
            // Dispatch admits a stopped holder again only with a claimed notice.
            // A different holder is queued by hand_over_split_task instead.
            let resumed = self.parts.state.find_task(&assigned.task).is_some_and(|found| {
                matches!(found.role, Role::Member | Role::Solo)
                    && found.member.status() == TaskStatus::Stopped
                    && found.member.agent().name() == assigned.agent.as_str()
            });
            if resumed {
                self.move_to(&assigned.task, team_id, TaskStatus::Queued, &mut pending.events)?;
            }
            self.record_assignment(team_id, assigned)?;
            self.open_item_round(team_id, assigned.item, now, &mut pending)?;
            self.hand_over_split_task(assigned, team_id, &mut pending)?;
            let round = self.round_of_item(team_id, assigned.item)?;
            self.release(&assigned.task, Why::Assigned(assigned.item), &mut pending)?;
            Ok((round, resumed))
        })();
        match activated {
            Ok((round, resumed)) => {
                // Logged only now: a rolled-back activation must leave no row that says the member was resumed.
                if resumed {
                    log_decision(
                        "assign",
                        &format!("task={}, item={}", assigned.task, assigned.item),
                        "resumed: stopped outside every round",
                    );
                }
                look.events.extend(pending.events);
                look.changed |= pending.changed;
                Ok(round)
            }
            Err(error) => {
                self.parts.state = previous;
                Err(error)
            }
        }
    }

    /// Starts a fresh holder session when a split part selects another agent.
    fn hand_over_split_task(
        &mut self,
        assigned: &Assigned,
        team_id: &TeamId,
        look: &mut Look,
    ) -> Result<(), OwnerError> {
        let found = self
            .parts
            .state
            .find_task(&assigned.task)
            .ok_or_else(|| OwnerError::LostTask {
                task: assigned.task.clone(),
            })?;
        if found.member.agent().name() != assigned.agent.as_str() {
            let from = found.member.agent().name().to_owned();
            let holder = self
                .participant_of(&assigned.agent)
                .ok_or_else(|| OwnerError::LostTask {
                    task: assigned.task.clone(),
                })?;
            let now = Timestamp::now(&self.parts.clock)?;
            self.parts
                .state
                .hand_over_task(&assigned.task, holder, now)
                .map_err(|source| OwnerError::HandOver {
                    task: assigned.task.clone(),
                    source,
                })?;
            self.move_to(&assigned.task, team_id, TaskStatus::Queued, &mut look.events)?;
            look.changed = true;
            self.queue_for_task(&assigned.task, CheckpointCause::HolderChanged);
            tracing::info!(event = LogEvent::TaskHandedOver.as_str(), team = %team_id,
                task = %assigned.task, from, to = %assigned.agent,
                "the next split part goes to a configured replacement in a fresh session");
        }
        Ok(())
    }

    /// Records that the member of `assigned` works on its item.
    fn record_assignment(&mut self, team_id: &TeamId, assigned: &Assigned) -> Result<(), OwnerError> {
        let mut team_mut = self
            .parts
            .state
            .team_mut(team_id)
            .ok_or_else(|| OwnerError::LostTeam { team: team_id.clone() })?;
        let mut item = team_mut.item_mut(assigned.item).ok_or_else(|| OwnerError::LostItem {
            team: team_id.clone(),
            item: assigned.item,
        })?;
        start_item(&mut item, assigned).map_err(|source| OwnerError::Item {
            team: team_id.clone(),
            item: assigned.item,
            source,
        })
    }

    /// Starts the branch of an item in the worktree of its member and says what came of it: `true` when the item can go
    /// on, `false` when the worktree refused. An unfinished revert with changes is warned once per task, item and cause; a
    /// git failure is warned on every look, as before. A switch that went through clears the task's earlier refusals.
    async fn switch_or_warn(
        &mut self,
        team_id: &TeamId,
        repo: &agent_core::config::RepoName,
        assigned: &Assigned,
        base: agent_core::ids::BranchName,
    ) -> bool {
        match self.switch_branch(repo, assigned, base).await {
            Ok(SwitchStep::Switched) => {
                // The task's worktree is on the branch of its item: its earlier refusals no longer apply.
                self.switch_warnings.retain(|(task, _, _)| task != &assigned.task);
                true
            }
            Ok(SwitchStep::Kept(kind)) => {
                // Looks repeat every few seconds: each refusal is warned once per task, item and cause.
                let cause = pick_name(kind);
                if self
                    .switch_warnings
                    .insert((assigned.task.clone(), assigned.item, cause.to_owned()))
                {
                    tracing::warn!(
                        event = LogEvent::WorktreeSwitchRefused.as_str(),
                        team = %team_id,
                        task = %assigned.task,
                        item = %assigned.item,
                        kept = cause,
                        "the worktree has an unfinished revert or cherry-pick with changes: the next item waits"
                    );
                }
                false
            }
            Err(error) => {
                // Not deduplicated: every look warns, and the history coalesces the repeats into one row with a count.
                tracing::warn!(
                    event = LogEvent::GitCallFailed.as_str(),
                    team = %team_id,
                    task = %assigned.task,
                    item = %assigned.item,
                    member = %assigned.agent,
                    error = %error_chain(&error),
                    "the worktree of a member cannot take the branch of its next item: the item waits and is tried again at the next look"
                );
                false
            }
        }
    }

    /// Starts the branch of an item in the worktree of the member that is given it. A revert or cherry-pick that the run
    /// before left finished is quit first; one with changes in the tree is kept, and the item waits for it. A branch of
    /// the item that the worktree still has, from an earlier assignment of the same item, is switched to and keeps its
    /// commits; it is not brought up to the base.
    async fn switch_branch(
        &self,
        repo: &agent_core::config::RepoName,
        assigned: &Assigned,
        base: agent_core::ids::BranchName,
    ) -> Result<SwitchStep, SwitchError> {
        let path = self.parts.store.home().worktree_dir(repo, &assigned.task);
        match tokio::fs::metadata(&path).await {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => {
                return Err(SwitchError::MissingWorktree { path, source: None });
            }
            Err(source) => {
                return Err(SwitchError::MissingWorktree {
                    path,
                    source: Some(source),
                });
            }
        }
        let text = path.to_str().ok_or_else(|| SwitchError::Path {
            path: path.clone(),
            source: None,
        })?;
        let worktree = AbsolutePath::from_str(text).map_err(|source| SwitchError::Path {
            path: path.clone(),
            source: Some(source),
        })?;
        let git = self.task_git_for(&assigned.task, &worktree, &assigned.agent);
        match git.quit_finished_pick().await.map_err(SwitchError::Git)? {
            PickCleared::Nothing => {}
            PickCleared::Quit(kind) => tracing::info!(
                event = LogEvent::WorktreeSwitched.as_str(),
                task = %assigned.task,
                item = %assigned.item,
                cleared = pick_name(kind),
                "a finished revert or cherry-pick was cleared before the next item"
            ),
            PickCleared::Kept(kind) => return Ok(SwitchStep::Kept(kind)),
        }
        let kept = git
            .local_branches()
            .await
            .map_err(SwitchError::Git)?
            .contains(&assigned.branch);
        if kept {
            git.switch_branch(&assigned.branch).await.map_err(SwitchError::Git)?;
            tracing::info!(
                event = LogEvent::WorktreeSwitched.as_str(),
                task = %assigned.task,
                item = %assigned.item,
                kept = "branch",
                "the item's branch was kept in the worktree and is switched to"
            );
            return Ok(SwitchStep::Switched);
        }
        let start = Revision::Commit(self.base_tip(repo, &git, &base).await.map_err(SwitchError::Git)?);
        git.switch_new_branch(&assigned.branch, &start)
            .await
            .map_err(SwitchError::Git)?;
        Ok(SwitchStep::Switched)
    }

    /// Gives the requests for workers to the free workers, the oldest request to the first worker in the configured
    /// order.
    ///
    /// The bus hands out the oldest queued request of every team. A request of another team is held while the queue is
    /// read on, and put back before the next team is looked at: each team's workers serve its own requests, and a team
    /// with a free worker does not keep another team's request from it.
    async fn serve_requests(&mut self, team_id: &TeamId, look: &mut Look) -> Result<(), OwnerError> {
        if self.request_recovery == super::owned_request::RequestRecovery::Pending {
            return Ok(());
        }
        let Some(Workers {
            in_order: workers,
            mut busy,
        }) = self.workers_of(team_id)?
        else {
            return Ok(());
        };
        let names: Vec<AgentName> = workers.iter().map(|(name, _)| name.clone()).collect();
        let mut held = Vec::new();
        // A request given back for a second try goes to a worker of another provider when one is free.
        while let Some(worker) = self.second_try_pick(team_id, &workers, &busy) {
            match self.take_request(team_id, (&worker, &workers), &mut held, look).await? {
                Taken::Served => busy.push(worker),
                Taken::Held => {}
                Taken::Nothing => break,
            }
        }
        while let Some(worker) = first_free_worker(&names, &busy).cloned() {
            match self.take_request(team_id, (&worker, &workers), &mut held, look).await? {
                Taken::Served => busy.push(worker),
                Taken::Held => {}
                Taken::Nothing => break,
            }
        }
        self.put_back(team_id, held).await;
        Ok(())
    }

    /// Whether the agent `name` is a worker in an active (not stopped) team crew.
    pub(in crate::daemon::owner) fn is_in_active_crew(&self, name: &AgentName) -> bool {
        self.parts.state.teams().iter().any(|t| {
            !round_state::is_stopped(t)
                && t.crew()
                    .roster()
                    .iter()
                    .any(|(role, m)| *role == Role::Worker && m.agent().name() == name.as_str())
        })
    }

    /// Evaluates the busy state, total runs and unsettled status of a worker agent across all teams.
    pub(in crate::daemon::owner) async fn worker_availability(&self, name: &AgentName) -> WorkerAvailability {
        self.worker_availability_except(name, None).await
    }

    /// Checks capacity while allowing the current result to be considered for its own retry.
    pub(in crate::daemon::owner) async fn worker_availability_except(
        &self,
        name: &AgentName,
        request: Option<RequestId>,
    ) -> WorkerAvailability {
        let running_in_teams = agent_core::decide::slot::runs_going(self.parts.state.teams())
            .into_iter()
            .filter(|g| g.agent == *name)
            .count();
        let serving_runs = self.serving.values().filter(|s| s.worker == *name).count();
        let total_runs = u32::try_from(running_in_teams)
            .unwrap_or(u32::MAX)
            .saturating_add(u32::try_from(serving_runs).unwrap_or(u32::MAX));
        let busy = serving_runs > 0;
        let mut unsettled = false;

        for team in self.parts.state.teams() {
            for (_, member) in team.crew().roster() {
                let task_dir = self.parts.store.home().task_dir(member.task());
                match request_workspace::read_each(&task_dir).await {
                    Ok(read) => {
                        for res in read {
                            match res {
                                Ok(workspace) => {
                                    if workspace.record().worker == *name && Some(workspace.record().request) != request
                                    {
                                        unsettled = true;
                                        break;
                                    }
                                }
                                Err(error) => {
                                    tracing::warn!(
                                        event = LogEvent::WorkerRequestDamaged.as_str(),
                                        task = %member.task(),
                                        error = %error_chain(&error),
                                        "workspace record cannot be read: conservatively treating worker as unsettled"
                                    );
                                    unsettled = true;
                                    break;
                                }
                            }
                        }
                    }
                    Err(error) => {
                        tracing::warn!(
                            event = LogEvent::WorkerRequestDamaged.as_str(),
                            task = %member.task(),
                            error = %error_chain(&error),
                            "workspace dir cannot be read: conservatively treating worker as unsettled"
                        );
                        unsettled = true;
                    }
                }
                if unsettled {
                    break;
                }
            }
            if unsettled {
                break;
            }
        }

        if self
            .cleanup_obligations
            .iter()
            .any(|o| o.workspace.record().worker == *name)
        {
            unsettled = true;
        }

        WorkerAvailability {
            busy,
            runs: total_runs,
            unsettled,
        }
    }

    /// The team that has `task` among its tasks.
    fn requester_team(&self, task: &TaskId) -> Option<TeamId> {
        self.parts
            .state
            .teams()
            .iter()
            .find(|team| team.find(task).is_some())
            .map(|team| team.id().clone())
    }

    /// Whether the team of `task` has workers of its own, which serve its requests instead of the pool.
    pub(super) fn requester_has_workers(&self, task: &TaskId) -> bool {
        self.requester_team(task).is_some_and(|team_id| {
            self.parts
                .state
                .team(&team_id)
                .is_some_and(|team| team.crew().roster().iter().any(|(role, _)| *role == Role::Worker))
        })
    }

    /// Serves queued requests for workers with free workers of the installation pool.
    #[expect(
        clippy::too_many_lines,
        reason = "loop checks busy state across teams, selects provider turn, dispatches, and handles held requests"
    )]
    pub(super) async fn serve_pool_requests(&mut self) -> Result<(), OwnerError> {
        if self.request_recovery == super::owned_request::RequestRecovery::Pending {
            return Ok(());
        }
        self.retry_cleanup_obligations().await;
        let pool = self.parts.settings.config.worker_agents().to_vec();
        if pool.is_empty() {
            return Ok(());
        }
        let run_limit = agent_core::decide::slot::limit_for(self.parts.settings.config.limits(), Tier::Worker);

        let open_requests = match self.parts.bus.helper_list(false).await {
            Ok(list) => list,
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::BusDown.as_str(),
                    error = %error_chain(&error),
                    "the queue of requests for pool workers cannot be read"
                );
                return Ok(());
            }
        };
        self.forget_left_waits(&open_requests).await;
        if open_requests.is_empty() {
            return Ok(());
        }

        let now = Timestamp::now(&self.parts.clock)?;
        if open_requests
            .iter()
            .any(|request| request.status == DelegationStatus::Queued)
        {
            self.refresh_poor_workers(now).await;
        }

        // Recover stranded Starting helpers that have no active serving task
        for req in &open_requests {
            if req.status == DelegationStatus::Starting
                && req
                    .worker
                    .as_ref()
                    .is_some_and(|worker| pool.contains(worker) && !self.is_in_active_crew(worker))
                && !self.serving.values().any(|s| s.request == req.id)
            {
                let update = DelegationUpdate {
                    status: Some(DelegationStatus::Queued),
                    task: None,
                    summary: None,
                };
                if let Err(err) = self.parts.bus.helper_set(req.id, &update).await {
                    tracing::warn!(
                        event = LogEvent::BusDown.as_str(),
                        request = %req.id,
                        error = %error_chain(&err),
                        "cannot reset stranded starting request to queued"
                    );
                }
            }
        }

        let refused = self.unavailable_agents_at(now);
        let free = self.not_of_paused_accounts(&pool, now);
        let mut pool_workers_data = Vec::new();
        for name in &pool {
            let Some(agent_conf) = self.parts.settings.config.agent(name) else {
                continue;
            };
            let provider = provider_of(agent_conf.cli, agent_conf.model.as_ref()).to_owned();
            let capabilities = agent_conf.capabilities.clone();
            let avail = self.worker_availability(name).await;
            let barred = self.is_in_active_crew(name) || refused.contains(name) || !free.contains(name);
            pool_workers_data.push(OwnedPoolWorker {
                name: name.clone(),
                provider,
                capabilities,
                busy: avail.busy || barred,
                barred,
                runs: avail.runs,
                unsettled: avail.unsettled,
            });
        }

        let returned = self.return_requests_nobody_took(&open_requests).await;
        for request in &returned {
            if self.is_agent_stage_request(*request) {
                Box::pin(self.stage_agent_wait_expired(*request)).await?;
            }
        }
        // While a restart waits, no new run starts: the requests stay queued and are not claimed from the bus until the
        // lease ends.
        if self.draining(Timestamp::now(&self.parts.clock)?) {
            return Ok(());
        }
        for req in open_requests {
            if req.status != DelegationStatus::Queued || returned.contains(&req.id) {
                continue;
            }
            if self.requester_has_workers(&req.from_task) {
                if let Some(team_id) = self.requester_team(&req.from_task) {
                    self.look_at(&team_id);
                }
                continue;
            }

            if !self.launch_allowed().await {
                break;
            }
            let journal = self.owned_journal(&req.from_task, req.id).await?;
            let recovering = journal.as_ref().is_some_and(|journal| journal.retained().is_some());
            if recovering {
                for worker in &mut pool_workers_data {
                    let availability = self.worker_availability_except(&worker.name, Some(req.id)).await;
                    worker.busy = availability.busy || worker.barred;
                    worker.runs = availability.runs;
                    worker.unsettled = availability.unsettled;
                }
            }
            let requires = Requires {
                capabilities: &req.requires,
            };

            // An account has its limit of runs over all its agents: a worker whose account has them going is not free, and
            // the request stays queued until one of those runs ends. The runs are counted anew for each request: the
            // one given to a worker a moment ago is among them.
            let going = self.all_runs_going();
            let chosen = {
                let pool_workers: Vec<PoolWorker<'_>> = pool_workers_data
                    .iter()
                    .map(|w| PoolWorker {
                        name: &w.name,
                        provider: &w.provider,
                        capabilities: w.capabilities.as_slice(),
                        busy: w.busy
                            || matches!(
                                slot_of(&self.parts.settings.config, &w.name, &going),
                                AccountSlot::Full(_)
                            ),
                        runs: w.runs,
                        unsettled: w.unsettled,
                    })
                    .collect();

                if let Some(again) = self.again.get(&req.id) {
                    second_try_pool_worker_in_turn(
                        &pool_workers,
                        &requires,
                        &again.worker,
                        &again.failed_provider,
                        &self.pool_dispatch.turns,
                        run_limit,
                    )
                    .map(|(name, prov)| (name.clone(), prov.to_owned()))
                } else if let Some(journal) = journal.as_ref().filter(|_| recovering) {
                    self.recovery_worker(journal, &pool_workers, &requires, run_limit)
                } else {
                    let last_served = LastServed(self.pool_dispatch.last_served_provider.as_deref());
                    next_pool_worker_in_turn(
                        &pool_workers,
                        &requires,
                        last_served,
                        &self.pool_dispatch.turns,
                        run_limit,
                    )
                    .map(|(name, prov)| (name.clone(), prov.to_owned()))
                }
            };

            let Some((worker_name, provider)) = chosen else {
                continue;
            };

            // Immediately reserve the chosen worker in pool_workers_data to avoid double dispatch in same pass
            if let Some(entry) = pool_workers_data.iter_mut().find(|w| w.name == worker_name) {
                entry.busy = true;
                entry.runs = entry.runs.saturating_add(1);
            }

            let worker_caps = self
                .parts
                .settings
                .config
                .agent(&worker_name)
                .map(|a| a.capabilities.clone())
                .unwrap_or_default();

            let request = match self
                .parts
                .bus
                .helper_next_with(&worker_name, &worker_caps, Some(req.id))
                .await
            {
                Ok(Some(request)) => request,
                Ok(None) => {
                    let avail = self.worker_availability(&worker_name).await;
                    if let Some(entry) = pool_workers_data.iter_mut().find(|w| w.name == worker_name) {
                        entry.busy = avail.busy || entry.barred;
                        entry.runs = avail.runs;
                        entry.unsettled = avail.unsettled;
                    }
                    continue;
                }
                Err(error) => {
                    tracing::warn!(
                        event = LogEvent::BusDown.as_str(),
                        worker = %worker_name,
                        request = %req.id,
                        error = %error_chain(&error),
                        "the request cannot be claimed from the bus"
                    );
                    let avail = self.worker_availability(&worker_name).await;
                    if let Some(entry) = pool_workers_data.iter_mut().find(|w| w.name == worker_name) {
                        entry.busy = avail.busy || entry.barred;
                        entry.runs = avail.runs;
                        entry.unsettled = avail.unsettled;
                    }
                    continue;
                }
            };

            if let Taken::Served = self.dispatch_pool_request(&worker_name, request).await {
                self.pool_dispatch.turns.served(&provider, &worker_name);
                self.pool_dispatch.last_served_provider = Some(provider);
            }

            let avail = self.worker_availability(&worker_name).await;
            if let Some(entry) = pool_workers_data.iter_mut().find(|w| w.name == worker_name) {
                entry.busy = avail.busy || entry.barred;
                entry.runs = avail.runs;
                entry.unsettled = avail.unsettled;
            }
        }

        Ok(())
    }

    /// Checks roster and pool runs together before returning notice bookkeeping failures.
    async fn stop_all_runs_outside_rounds(&mut self, team: &TeamId) -> Result<(), super::OwnerError> {
        let roster = self.stop_runs_outside_rounds(team).await;
        let pool = self.stop_pool_runs_outside_rounds(team).await;
        match (roster, pool) {
            (Ok(()), Ok(())) => Ok(()),
            (Err(error), Ok(())) | (Ok(()), Err(error)) => Err(error),
            (Err(roster), Err(pool)) => {
                // Both scans must finish; preserve the first failure and report the second here.
                tracing::warn!(
                    event = LogEvent::WorkerRequestDamaged.as_str(),
                    team = %team,
                    error = %error_chain(&pool),
                    "pool enforcement also reported an error"
                );
                Err(roster)
            }
        }
    }

    /// Dispatches a single request to a dedicated pool worker workspace.
    async fn dispatch_pool_request(&mut self, worker_name: &AgentName, request: DelegationRequest) -> Taken {
        if let Err(error) = self.try_dispatch_pool_request(worker_name, &request).await {
            if self.answered_requests.contains(&request.id) {
                tracing::warn!(
                    event = LogEvent::WorkerRequestDamaged.as_str(),
                    request = %request.id,
                    worker = %worker_name,
                    error = %error_chain(&error),
                    "outside-round pool request was ended but its notice could not be saved"
                );
                return Taken::Served;
            }
            if matches!(error, PoolDispatchError::RequesterNotFound(_)) {
                let update = DelegationUpdate {
                    status: Some(DelegationStatus::Failed),
                    task: None,
                    summary: Some("the requester's task no longer exists".to_owned()),
                };
                if let Err(bus_err) = self.parts.bus.helper_set(request.id, &update).await {
                    tracing::warn!(
                        event = LogEvent::BusDown.as_str(),
                        request = %request.id,
                        error = %error_chain(&bus_err),
                        "cannot fail the request of a requester task that no longer exists"
                    );
                } else {
                    self.forget_wait_of(request.id, &request.from_task).await;
                    tracing::info!(
                        event = LogEvent::WorkerRequestReturned.as_str(),
                        request = %request.id,
                        task = %request.from_task,
                        "a worker request whose requester task no longer exists was failed"
                    );
                }
                return Taken::Held;
            }
            tracing::warn!(
                event = LogEvent::WorkerRequestDamaged.as_str(),
                request = %request.id,
                worker = %worker_name,
                error = %error_chain(&error),
                "failed to dispatch pool worker request; returning request to queue"
            );
            let update = DelegationUpdate {
                status: Some(DelegationStatus::Queued),
                task: None,
                summary: None,
            };
            if let Err(bus_err) = self.parts.bus.helper_set(request.id, &update).await {
                tracing::warn!(
                    event = LogEvent::BusDown.as_str(),
                    request = %request.id,
                    error = %error_chain(&bus_err),
                    "cannot reset request status to queued after dispatch failure"
                );
            }
            return Taken::Held;
        }
        Taken::Served
    }

    #[expect(
        clippy::too_many_lines,
        reason = "dispatching a pool worker prepares the dedicated workspace, derives the branch, shapes the prompt, configures MCP, and spawns the job"
    )]
    pub(in crate::daemon::owner) async fn try_dispatch_pool_request(
        &mut self,
        worker_name: &AgentName,
        request: &DelegationRequest,
    ) -> Result<(), PoolDispatchError> {
        let Some(found) = self.parts.state.find_task(&request.from_task) else {
            return Err(PoolDispatchError::RequesterNotFound(request.from_task.clone()));
        };
        // While a restart waits, the request stays queued: dispatching returns without claiming or starting a run.
        if self.draining(Timestamp::now(&self.parts.clock)?) {
            return Ok(());
        }
        let team = found.team.clone();
        let requester_task = request.from_task.clone();
        let requester_repo = team.repo().clone();

        let retained = self
            .owned_journal(&request.from_task, request.id)
            .await
            .map_err(Box::new)?
            .and_then(|journal| journal.retained().map(|retained| retained.workspace.clone()));
        let worker_task = match &retained {
            Some(workspace) => workspace.record().worker_task.clone(),
            None => TaskId::generate(&self.parts.clock, &mut self.parts.rng)?,
        };
        let attempt = if retained.is_none() && !self.again.contains_key(&request.id) {
            outside_round_pool::PoolAttempt::Initial
        } else {
            outside_round_pool::PoolAttempt::Repeated
        };
        if self
            .admit_pool_run(request, worker_name, &worker_task, attempt)
            .await
            .map_err(Box::new)?
            == agent_core::decide::visible::RunPermit::OutsideRound
        {
            return Ok(());
        }
        let run = RunId::generate(&self.parts.clock, &mut self.parts.rng)?;

        let requester_worktree = self.parts.store.home().worktree_dir(&requester_repo, &requester_task);
        let requester_path_str = requester_worktree
            .to_str()
            .ok_or_else(|| PoolDispatchError::NonUtf8Path(requester_worktree.clone()))?;
        let requester_abs = AbsolutePath::from_str(requester_path_str)?;
        let requester_git = self.task_git_for(&requester_task, &requester_abs, &request.from);

        let base_commit = match &retained {
            Some(workspace) => workspace.record().base.clone(),
            // An agent stage check judges one commit of the stage, not the requester's working head.
            None => match self.stage_agents.commit_of(request.id) {
                Some(commit) => commit.clone(),
                None => requester_git.rev_parse(&Revision::Head).await?,
            },
        };

        let requester_round = match self.requester_round(team.id(), &requester_task) {
            Some(r) => r,
            None => RoundId::generate(&self.parts.clock, &mut self.parts.rng)?,
        };
        let branch = match &retained {
            Some(workspace) => workspace.record().branch.clone(),
            None => request_workspace::branch(worker_name, &worker_task)?,
        };

        let workspace = match &retained {
            Some(workspace) => workspace.clone(),
            None => RequestWorkspace::try_from(WorkspaceRecord {
                request: request.id,
                requester: request.from.clone(),
                requester_task: requester_task.clone(),
                requester_round,
                requester_repo: requester_repo.clone(),
                worker: worker_name.clone(),
                worker_task: worker_task.clone(),
                branch: branch.clone(),
                base: base_commit.clone(),
                stage: request_workspace::Stage::Working,
            })?,
        };

        // An agent stage check's workspace is prepared from the stage's source, not from the requester's worktree:
        // `after_pr_merged` and `before_task_closes` run after the lead's worktree is removed, so the requester's git
        // would have nothing to open. An ordinary request keeps its requester's worktree.
        let stage_source = self.stage_agents.source_of(request.id).cloned();
        let stage_git = stage_source.as_ref().map(|source| {
            self.git_for_checkout(
                source,
                agent_runtime::git::CommitIdentity::for_agent(self.parts.settings.config.git(), &request.from),
            )
        });
        let workspace_git = stage_git.unwrap_or(requester_git);
        if retained.is_none() {
            request_workspace::prepare(self.parts.store.home(), &workspace_git, &workspace).await?;
            // The hosted bus of a sandboxed worker needs the protected identity of its new worktree.
            let prepared_worktree =
                request_workspace::worktree_of(self.parts.store.home(), &requester_repo, &worker_task)?;
            crate::bus_identity::record_created(self.parts.store.home(), prepared_worktree.as_path());
        }

        let again_saved = self.again.get(&request.id).cloned();

        let step_result: Result<(), PoolDispatchError> = async {
            let worker_worktree_path =
                request_workspace::worktree_of(self.parts.store.home(), &requester_repo, &worker_task)?;
            let working_dir = worker_worktree_path.clone();

            let Some(agent_conf) = self.parts.settings.config.agent(worker_name) else {
                return Err(PoolDispatchError::WorkerConfigNotFound(worker_name.clone()));
            };
            let setup_cli = agent_conf.cli;
            let setup_model = agent_conf.model.clone();
            let setup_args = agent_conf.args.clone();
            let setup_context = agent_conf.context;
            let setup_output = agent_conf.output;

            let questions_file = self
                .parts
                .store
                .home()
                .run_questions_file(&worker_task, NonZeroU32::MIN);
            let session_id = super::start::new_session_id(&mut self.parts.rng)?;
            let mode = RunMode::New { session_id };

            let given = self.given_again(team.id(), request, worker_name, &worker_task);

            let input = PromptInput {
                kind: PromptKind::First,
                agent: worker_name.as_str(),
                tier: Tier::Worker,
                role: Role::Worker,
                task: &worker_task,
                repo: &requester_repo,
                worktree: worker_worktree_path.as_path(),
                questions_file: &questions_file,
                number: NonZeroU32::MIN,
                brief: "",
                item: None,
                item_changed: false,
                session_prompt: None,
                team_items: &[],
                checkpoint: None,
                serena: Serena::Without,
                sandboxed: SandboxedRun::from_flag(super::start::sandboxed_run(
                    &self.parts.settings.config,
                    &agent_core::state::Participant::Worker(worker_name.clone()),
                )),
            };
            let texts = PromptTexts {
                harness: &self.parts.texts,
                rules: &self.parts.rules,
            };
            let composed = compose(&texts, &input)?;

            let mut prompt = crate::daemon::team::shape_pool_worker(&self.parts.team_texts, &composed, &given)?;
            if retained.is_some() {
                // A request that goes back to the queue is started by the next worker from the last checkpoint.
                let history = self.parts.store.home().history_file();
                let taken_over = super::job_checkpoint::TakenOver::Request { task: &worker_task };
                let rounds = vec![workspace.record().requester_round.clone()];
                self.job_handed_over(&worker_task, &worker_task, team.id(), rounds.clone())
                    .await;
                if let Some(briefing) =
                    super::job_checkpoint::job_briefing(&self.parts.texts, history, rounds, taken_over).await?
                {
                    prompt.push_str("\n\n");
                    prompt.push_str(&briefing);
                }
            }

            let delivery = super::findings::Delivery {
                config: self.parts.settings.config_for(&requester_repo),
                home: self.parts.store.home(),
                bus: &self.parts.bus,
                texts: &self.parts.texts,
                clock: &self.parts.clock,
                zone: self.parts.zone,
            };
            if let Some(section) = delivery
                .for_request(team.id(), &worker_task, &requester_repo, request.id)
                .await
            {
                prompt.push_str("\n\n");
                prompt.push_str(&section);
            }

            let binaries = self.parts.settings.config.binaries();
            let home_abs = self.parts.store.home().absolute_root().clone();
            let bus_dir = AgentBus::new(binaries.agentbus.clone(), home_abs.clone()).bus_dir();

            let agentbus_bin = binaries
                .agentbus
                .as_path()
                .to_str()
                .ok_or_else(|| PoolDispatchError::NonUtf8Path(binaries.agentbus.as_path().to_path_buf()))?
                .to_owned();
            let task_dir_buf = self.parts.store.home().task_dir(&worker_task);
            let task_dir_str = task_dir_buf
                .to_str()
                .ok_or_else(|| PoolDispatchError::NonUtf8Path(task_dir_buf.clone()))?
                .to_owned();
            let worktree_str = worker_worktree_path
                .as_path()
                .to_str()
                .ok_or_else(|| PoolDispatchError::NonUtf8Path(worker_worktree_path.as_path().to_path_buf()))?
                .to_owned();
            let home_str = home_abs
                .as_path()
                .to_str()
                .ok_or_else(|| PoolDispatchError::NonUtf8Path(home_abs.as_path().to_path_buf()))?
                .to_owned();
            let bus_dir_str = bus_dir
                .to_str()
                .ok_or_else(|| PoolDispatchError::NonUtf8Path(bus_dir.clone()))?
                .to_owned();

            let mut words = vec![
                agentbus_bin,
                "serve".to_owned(),
                "--agent".to_owned(),
                worker_name.to_string(),
                "--task".to_owned(),
                worker_task.to_string(),
                "--task-dir".to_owned(),
                task_dir_str,
                "--repo".to_owned(),
                requester_repo.to_string(),
                "--worktree".to_owned(),
                worktree_str,
                "--branch".to_owned(),
                branch.to_string(),
                "--tier".to_owned(),
                "worker".to_owned(),
                "--investigations".to_owned(),
                "off".to_owned(),
                "--home".to_owned(),
                home_str,
                "--dir".to_owned(),
                bus_dir_str,
            ];
            let workers = self.parts.settings.config.worker_agents();
            if !workers.is_empty() {
                let names: Vec<&str> = workers.iter().map(AgentName::as_str).collect();
                words.extend(["--workers".to_owned(), names.join(",")]);
            }
            let mut mcp_servers = BTreeMap::new();
            let cmd = CommandLine::try_from(words)?;
            mcp_servers.insert(McpServerKind::Agentbus, cmd);

            // Everything fallible must finish before a job owns the workspace.
            let recovery_enabled = self
                .parts
                .bus
                .helper_recovery(request.id)
                .await
                .map_err(|error| Box::new(super::OwnerError::from(error)))?;
            let started = Timestamp::now(&self.parts.clock)?;
            let usage = if retained.is_some() {
                super::owned_request::WorkspaceUse::Retained
            } else {
                super::owned_request::WorkspaceUse::New
            };
            self.start_owned_attempt(&workspace, worker_name, &run, usage)
                .await
                .map_err(Box::new)?;
            let identity = CommitIdentity::for_agent(self.parts.settings.config.git(), worker_name);
            let job = RunJob {
                sandbox_profile: agent_runtime::run::SandboxProfile::Standard,
                task: worker_task.clone(),
                run,
                cli: setup_cli,
                model: setup_model,
                extra_args: setup_args,
                mode,
                prompt,
                working_dir,
                identity,
                mcp_servers,
                context: setup_context,
                output: setup_output,
            };

            // Query the requester's run before record_pool_run moves requester_task.
            let asked_by = self
                .parts
                .state
                .find_task(&requester_task)
                .and_then(|f| f.member.current_run().map(|run| run.id().clone()));

            let check = match self.parts.bus.helper_work(request.id).await {
                Ok(work) => work.check,
                Err(error) => {
                    tracing::warn!(
                        event = LogEvent::CheckpointFailed.as_str(),
                        request = %request.id,
                        cause = "request_check",
                        error = %error_chain(&error),
                        "the check of a request cannot be read: its checkpoints do not tell it"
                    );
                    None
                }
            };
            let facts = super::job_checkpoint::JobFacts {
                team: team.id().clone(),
                round: workspace.record().requester_round.clone(),
                job: agent_core::history::CheckpointJob::WorkerRequest,
                tier: Tier::Worker,
                task: worker_task.clone(),
                worktree: worker_worktree_path.as_path().to_path_buf(),
                meant: agent_core::history::request_meant(&request.request, check.as_deref()),
                start: base_commit.clone(),
                pull_request: None,
                review_pass: None,
                findings_file: None,
                findings_seen: String::new(),
                last_check: None,
            };
            self.job_started(facts, CheckpointCause::RequestStarted).await;
            let agent_identity = AgentIdentity {
                name: worker_name.to_string(),
                tier: Tier::Worker,
                cli: job.cli,
                model: job.model.clone(),
            };
            let start = RunStart {
                run: job.run.clone(),
                team: team.id().clone(),
                task: worker_task.clone(),
                at: started,
                agent: agent_identity,
                role: Role::Worker,
                rounds: vec![workspace.record().requester_round.clone()],
                why: RunWhy::Request { asked_by },
                prompt: job.prompt.clone(),
                worktree: job.working_dir.clone(),
                branch: branch.clone(),
                session: None,
            };
            self.rearm_pool_notice(request, &worker_task, &start.run)
                .await
                .map_err(Box::new)?;
            let sandbox = Some(self.sandbox_context_for_worker(worker_name, &requester_task, team.repo()));
            self.record_pool_run(
                worker_task.clone(),
                Served {
                    request: request.id,
                    requester: request.from.clone(),
                    requester_task,
                    worker: worker_name.clone(),
                    started,
                    base: Some(base_commit.to_string()),
                },
                team.id().clone(),
            );
            self.record_pool_run_start(start);
            if attempt == outside_round_pool::PoolAttempt::Initial {
                self.pool_dispatch.first_runs.insert(worker_task.clone());
            }

            let run_span = tracing::error_span!("task", team = %team.id(), task = %worker_task);
            let account = self.account_of(worker_name);
            self.spawn_job(worker_task.clone(), job, account, sandbox, run_span);

            if !recovery_enabled {
                self.tell_bus(
                    team.id(),
                    request_update(request.id, DelegationStatus::Running, Some(worker_task.clone())),
                );
            }
            tracing::info!(
                event = LogEvent::RequestDelegated.as_str(),
                team = %team.id(),
                request = %request.id,
                %worker_name,
                "a request is given to a pool worker"
            );
            Ok(())
        }
        .await;

        if let Err(err) = step_result {
            if let Some(again) = again_saved {
                self.again.insert(request.id, again);
            }
            if retained.is_none()
                && let Err(cleanup_err) =
                    request_workspace::release(self.parts.store.home(), &workspace_git, &workspace).await
            {
                tracing::warn!(
                    event = LogEvent::WorkerRequestDamaged.as_str(),
                    request = %request.id,
                    error = %error_chain(&cleanup_err),
                    "cannot release workspace after failed dispatch"
                );
                self.cleanup_obligations.push(CleanupObligation {
                    requester_git: workspace_git,
                    workspace,
                });
            }
            return Err(err);
        }

        Ok(())
    }

    /// Retries outstanding cleanup obligations, freeing workers whose workspace release failed earlier.
    pub(in crate::daemon::owner) async fn retry_cleanup_obligations(&mut self) {
        if self.cleanup_obligations.is_empty() {
            return;
        }
        let mut remaining = Vec::new();
        for obligation in std::mem::take(&mut self.cleanup_obligations) {
            match request_workspace::release(
                self.parts.store.home(),
                &obligation.requester_git,
                &obligation.workspace,
            )
            .await
            {
                Ok(()) => {
                    tracing::info!(
                        event = LogEvent::RequestDelegated.as_str(),
                        request = %obligation.workspace.record().request,
                        worker = %obligation.workspace.record().worker,
                        "cleaned up pending workspace obligation after earlier release failure"
                    );
                }
                Err(err) => {
                    tracing::warn!(
                        event = LogEvent::WorkerRequestDamaged.as_str(),
                        request = %obligation.workspace.record().request,
                        error = %error_chain(&err),
                        "retrying workspace release failed; retaining cleanup obligation"
                    );
                    remaining.push(obligation);
                }
            }
        }
        self.cleanup_obligations = remaining;
    }

    /// A run of a pool worker that ended.
    pub(super) fn settle_pool_worker_run(
        &mut self,
        task: &TaskId,
        served: &Served,
        outcome: Outcome,
    ) -> Result<(), OwnerError> {
        let team_id = self
            .parts
            .state
            .find_task(&served.requester_task)
            .map(|f| f.team.id().clone());

        // An agent stage check judges the worker's report itself: its ending is kept so the check is settled as a
        // stage check, whatever ended the run. Without this the check would be settled with no ending and dropped.
        if self.is_agent_stage_request(served.request) {
            let (ending, summary) = Owner::ending_of(&outcome);
            self.keep_stage_agent_ending(served.request, super::rounds::stages_agent::stage_ending_of(ending));
            if let Some(team_id) = team_id {
                if let Err(error) =
                    self.keep_worker_result(&team_id, served, task, crate::daemon::team::worker_report(&summary))
                {
                    tracing::warn!(
                        event = LogEvent::WorkerRequestDamaged.as_str(),
                        request = %served.request,
                        error = %error_chain(&error),
                        "the result of a stage-check worker cannot be kept: it is tried again at the next look"
                    );
                }
                self.look_at(&team_id);
            }
            return Ok(());
        }

        let req_outcome = match outcome {
            Outcome::Verdict(verdict) => match *verdict {
                RunVerdict::Finished(run) => {
                    request_outcome(&run.classified.end, TaskStatus::Done, run.final_message.as_deref())
                }
                RunVerdict::Interrupted { .. } => Some(RequestOutcome::Failed {
                    how: WorkerEnd::Stopped,
                    said: None,
                }),
            },
            Outcome::Failed(reason) => Some(RequestOutcome::Failed {
                how: WorkerEnd::NoStatus,
                said: Some(reason),
            }),
        };
        if let Some(team_id) = team_id {
            match req_outcome {
                Some(RequestOutcome::Done { summary }) => {
                    if let Err(error) = self.keep_worker_result(&team_id, served, task, summary.clone()) {
                        tracing::warn!(
                            event = LogEvent::WorkerRequestDamaged.as_str(),
                            request = %served.request,
                            error = %error_chain(&error),
                            "the result of a pool worker cannot be kept: the requester is given the worker's report unchecked"
                        );
                        Self::drop_try(&self.parts.store.home().task_dir(task), served.request);
                        for job in answer_jobs(&self.parts.team_texts, served, RequestOutcome::Done { summary })? {
                            self.outbox.push_back(Outbound {
                                team: team_id.clone(),
                                job,
                            });
                        }
                        self.answered_requests.insert(served.request);
                    }
                    self.look_at(&team_id);
                }
                Some(outcome @ RequestOutcome::Failed { .. }) => {
                    self.pool_dispatch.turns.failed(&served.worker);
                    Self::drop_try(&self.parts.store.home().task_dir(task), served.request);
                    for job in answer_jobs(&self.parts.team_texts, served, outcome)? {
                        self.outbox.push_back(Outbound {
                            team: team_id.clone(),
                            job,
                        });
                    }
                    self.answered_requests.insert(served.request);
                    self.look_at(&team_id);
                }
                None => {
                    self.look_at(&team_id);
                }
            }
        }
        Ok(())
    }

    /// Takes the oldest queued request for `worker` from the bus and starts the worker's run on it.
    async fn take_request(
        &mut self,
        team_id: &TeamId,
        (worker, workers): (&AgentName, &[(AgentName, TaskId)]),
        held: &mut Vec<RequestId>,
        look: &mut Look,
    ) -> Result<Taken, OwnerError> {
        let request = match self.parts.bus.helper_next(worker).await {
            Ok(Some(request)) => request,
            Ok(None) => return Ok(Taken::Nothing),
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::BusDown.as_str(),
                    team = %team_id,
                    %worker,
                    error = %error_chain(&error),
                    "the queue of requests for workers cannot be read: it is tried again at the next look"
                );
                return Ok(Taken::Nothing);
            }
        };
        let Some((_, task)) = workers.iter().find(|(name, _)| name == worker).cloned() else {
            return Ok(Taken::Nothing);
        };
        if !self.is_member(team_id, &request.from_task) {
            held.push(request.id);
            return Ok(Taken::Held);
        }
        log_decision(
            "first_free_worker",
            &json!({"workers": workers.iter().map(|(name, _)| name).collect::<Vec<_>>()}),
            &json!({"worker": worker, "request_id": request.id}),
        );
        // The commit the worker's worktree is at: the files the worker changes are those since.
        let base = self.worker_head(team_id, &task, worker).await;
        let started = Timestamp::now(&self.parts.clock)?;
        let given = self.given_again(team_id, &request, worker, &task);
        self.release(&task, Why::Delegated(Box::new(given)), look)?;
        self.serving.insert(
            task.clone(),
            Served {
                request: request.id,
                requester: request.from.clone(),
                requester_task: request.from_task.clone(),
                worker: worker.clone(),
                started,
                base,
            },
        );
        if !self.parts.bus.helper_recovery(request.id).await? {
            self.tell_bus(
                team_id,
                request_update(request.id, DelegationStatus::Running, Some(task)),
            );
        }
        tracing::info!(
            event = LogEvent::RequestDelegated.as_str(),
            team = %team_id,
            request = %request.id,
            %worker,
            "a request is given to a worker"
        );
        Ok(Taken::Served)
    }

    /// Puts the requests of other teams that the look at `team_id` took from the bus back in the queue at once, so that
    /// the next team looked at finds them; one the bus does not take now is tried again at the next turn of the loop.
    async fn put_back(&mut self, team_id: &TeamId, held: Vec<RequestId>) {
        for request in held {
            let update = DelegationUpdate {
                status: Some(DelegationStatus::Queued),
                task: None,
                summary: None,
            };
            if let Err(error) = self.parts.bus.helper_set(request, &update).await {
                tracing::warn!(
                    event = LogEvent::BusDown.as_str(),
                    team = %team_id,
                    %request,
                    error = %error_chain(&error),
                    "a request of another team cannot be put back now: it is tried again at the next turn"
                );
                self.tell_bus(team_id, BusJob::Answer { request, update });
            }
        }
    }

    /// The workers of `team` in the configured order with their tasks, and those that cannot take a request now;
    /// `None` for a team that is not there or has no workers to ask.
    pub(super) fn workers_of(&self, team_id: &TeamId) -> Result<Option<Workers>, OwnerError> {
        let Some(team) = self.parts.state.team(team_id) else {
            return Ok(None);
        };
        if team.crew().coordinator().is_none() {
            return Ok(None);
        }
        let mut workers = Vec::new();
        let mut busy = Vec::new();
        let names: Vec<AgentName> = team
            .crew()
            .roster()
            .into_iter()
            .filter(|(role, _)| *role == Role::Worker)
            .map(|(_, member)| member.agent().name().parse())
            .collect::<Result<_, _>>()?;
        // A worker whose account is paused takes no request: it is busy for every choice, the second try included.
        let free = self.not_of_paused_accounts(&names, Timestamp::now(&self.parts.clock)?);
        for (_, member) in team
            .crew()
            .roster()
            .into_iter()
            .filter(|(role, _)| *role == Role::Worker)
        {
            let name: AgentName = member.agent().name().parse()?;
            // A worker whose result is not settled yet is busy: its worktree is what the check reads and the commit comes from.
            if member.status() != TaskStatus::Waiting
                || !free.contains(&name)
                || self.serving.contains_key(member.task())
                || agent_runtime::worker_request::has_pending_except(
                    &self.parts.store.home().task_dir(member.task()),
                    &self.answered_requests,
                )
            {
                busy.push(name.clone());
            }
            workers.push((name, member.task().clone()));
        }
        Ok(Some(Workers {
            in_order: workers,
            busy,
        }))
    }

    /// Whether `task` is a task of `team`.
    fn is_member(&self, team: &TeamId, task: &TaskId) -> bool {
        self.parts
            .state
            .team(team)
            .is_some_and(|found| found.find(task).is_some())
    }

    /// Keeps `job` for the bus: it is done at the next turn of the loop, and again until the bus takes it.
    pub(super) fn tell_bus(&mut self, team: &TeamId, job: BusJob) {
        self.outbox.push_back(Outbound {
            team: team.clone(),
            job,
        });
    }

    // ---- the end of a run -----------------------------------------------------------------------------------

    /// A solo task whose item is under way waits for it, and for the next one, instead of ending.
    pub(super) fn solo_waits_for_its_items(
        &self,
        role: Role,
        team: &TeamId,
        settled: super::Settled,
    ) -> super::Settled {
        match settled {
            super::Settled::Status(TaskStatus::Done)
                if role == Role::Solo && self.parts.state.team(team).is_some_and(item_in_flight) =>
            {
                super::Settled::Status(TaskStatus::Waiting)
            }
            other => other,
        }
    }

    /// A reviewer whose review is given waits for the next one while its team goes on, instead of ending: the team has one
    /// task for an investigator, which reviews every pull request of the team and the same one again after a fix pass.
    pub(super) fn reviewer_waits(&self, role: Role, team: &TeamId, settled: super::Settled) -> super::Settled {
        match settled {
            super::Settled::Status(TaskStatus::Done)
                if matches!(role, Role::Reviewer | Role::Security)
                    && self.parts.state.team(team).is_some_and(|found| !is_finished(found)) =>
            {
                super::Settled::Status(TaskStatus::Waiting)
            }
            other => other,
        }
    }

    /// Reads the current HEAD commit of `task`'s worktree for a member's `DONE` notice, returning `None` (after
    /// warning) when the worktree or HEAD cannot be read so the notice is not dropped.
    pub(super) async fn member_branch_tip(&self, task: &TaskId, located: &Located) -> Option<CommitId> {
        let team = self.parts.state.team(&located.team)?;
        let path = self.parts.store.home().worktree_dir(team.repo(), task);
        let Some(text) = path.to_str() else {
            tracing::warn!(
                team = %located.team,
                task = %task,
                path = %path.display(),
                "member worktree path is not UTF-8; no git call was made; sending MemberFinished notice"
            );
            return None;
        };
        let worktree = match AbsolutePath::from_str(text) {
            Ok(worktree) => worktree,
            Err(error) => {
                tracing::warn!(
                    team = %located.team,
                    task = %task,
                    error = %error_chain(&error),
                    "member worktree path is invalid; no git call was made; sending MemberFinished notice"
                );
                return None;
            }
        };
        let agent = match AgentName::from_str(&located.agent) {
            Ok(agent) => agent,
            Err(error) => {
                tracing::warn!(
                    team = %located.team,
                    task = %task,
                    error = %error_chain(&error),
                    "member agent name is invalid; no git call was made; sending MemberFinished notice"
                );
                return None;
            }
        };
        let git = self.task_git_for(task, &worktree, &agent);
        match git.rev_parse(&Revision::Head).await {
            Ok(head) => Some(head),
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::GitCallFailed.as_str(),
                    team = %located.team,
                    task = %task,
                    error = %error_chain(&error),
                    "member branch tip could not be read; sending MemberFinished notice"
                );
                None
            }
        }
    }

    /// Returns `true` when [`Owner::after_run`] would queue a [`BusNotice::MemberFinished`] notice for `task`,
    /// so callers read the member's branch tip only when suppression can apply.
    ///
    /// # Errors
    /// [`OwnerError`] when a name of the team is not an agent name.
    pub(super) fn would_queue_member_finished(
        &self,
        task: &TaskId,
        located: &Located,
        end: &RunEnd,
        message: Option<&str>,
    ) -> Result<bool, OwnerError> {
        let Some(found) = self.parts.state.find_task(task) else {
            return Ok(false);
        };
        if found.team.crew().coordinator().is_none() || found.member.owes_lead() {
            return Ok(false);
        }
        Ok(matches!(
            notice_for(found.team, located.role, found.member, end, message)?,
            Some(told) if matches!(told.notice, BusNotice::MemberFinished { .. })
        ))
    }

    /// What the end of a run of a team's task means for the others: the coordinator is told about a member, a requester
    /// about its request; and the team is looked at.
    ///
    /// # Errors
    /// [`OwnerError`] when a name of the team is not an agent name.
    pub(super) fn after_run(
        &mut self,
        task: &TaskId,
        located: &Located,
        end: &RunEnd,
        message: Option<&str>,
    ) -> Result<(), OwnerError> {
        self.after_run_with_tip(task, located, end, message, None)
    }

    /// Like [`Owner::after_run`], with `tip` holding the member's branch HEAD read asynchronously before a `DONE`
    /// notice so a repeat `DONE` at the same tip posts no new `MemberFinished` notice.
    ///
    /// # Errors
    /// [`OwnerError`] when a name of the team is not an agent name.
    pub(super) fn after_run_with_tip(
        &mut self,
        task: &TaskId,
        located: &Located,
        end: &RunEnd,
        message: Option<&str>,
        tip: Option<CommitId>,
    ) -> Result<(), OwnerError> {
        if let Some(found) = self.parts.state.find_task(task)
            && found.team.crew().coordinator().is_some()
        {
            // A member's work that is its lead's now is told as such, with its briefing, not as a failure: the work is owed
            // to the lead in the state, and the briefing is gathered at the next turn of the loop.
            let told = if found.member.owes_lead() {
                None
            } else if matches!(
                end,
                &RunEnd::Reported {
                    outcome: RunOutcome::Failed
                }
            ) && found.member.status() != TaskStatus::Failed
            {
                // A failed run that the daemon retried for "no tool call" is not a failure of the task: the task is
                // queued again in a new session, and the coordinator is told only if the retried run fails too.
                None
            } else {
                notice_for(found.team, located.role, found.member, end, message)?
            };
            if let Some(told) = told {
                let suppress = if let BusNotice::MemberFinished { item, .. } = &told.notice
                    && let Some(head) = tip
                {
                    if self.member_finished_tips.get(task) == Some(&head) {
                        tracing::info!(
                            event = LogEvent::MemberFinishedRepeat.as_str(),
                            team = %located.team,
                            task = %task,
                            item = item.as_ref().map(tracing::field::display),
                            head = %head,
                            "member reported DONE again at the same tip; no notice sent"
                        );
                        true
                    } else {
                        self.member_finished_tips.insert(task.clone(), head);
                        false
                    }
                } else {
                    false
                };
                if !suppress {
                    self.outbox.push_back(Outbound {
                        team: located.team.clone(),
                        job: BusJob::Tell {
                            to: told.to,
                            notice: told.notice,
                        },
                    });
                }
            }
            let served = self.serving.get(task).cloned();
            if let Some(served) = served
                && let Some(outcome) = request_outcome(end, found.member.status(), message)
            {
                self.serving.remove(task);
                match outcome {
                    // The result of a worker that ended DONE is checked, and its commit brought over, before the requester
                    // is told: the next look at the team settles it.
                    RequestOutcome::Done { summary } => {
                        if let Err(error) = self.keep_worker_result(&located.team, &served, task, summary.clone()) {
                            // Without its file the result cannot be settled: the requester gets the worker's report, as
                            // before, rather than nothing.
                            tracing::warn!(
                                event = LogEvent::WorkerRequestDamaged.as_str(),
                                request = %served.request,
                                error = %error_chain(&error),
                                "the result of a worker cannot be kept: the requester is given the worker's report unchecked"
                            );
                            Self::drop_try(&self.parts.store.home().task_dir(task), served.request);
                            for job in answer_jobs(&self.parts.team_texts, &served, RequestOutcome::Done { summary })? {
                                self.outbox.push_back(Outbound {
                                    team: located.team.clone(),
                                    job,
                                });
                            }
                        }
                    }
                    outcome @ RequestOutcome::Failed { .. } => {
                        // The request is answered here, not from a file: the try that came with it goes with it.
                        Self::drop_try(&self.parts.store.home().task_dir(task), served.request);
                        for job in answer_jobs(&self.parts.team_texts, &served, outcome)? {
                            self.outbox.push_back(Outbound {
                                team: located.team.clone(),
                                job,
                            });
                        }
                    }
                }
            }
        }
        self.look_at(&located.team);
        Ok(())
    }

    // ---- the end of a team ----------------------------------------------------------------------------------

    /// Closes `team` when its work is over: its waiting tasks end, the bus is told, and so is the human, once. A team
    /// with `before_task_closes` checks stays open while its acceptance is not accepted.
    pub(super) async fn close_if_finished(&mut self, team_id: &TeamId, look: &mut Look) -> Result<(), OwnerError> {
        let Some(team) = self.parts.state.team(team_id) else {
            return Ok(());
        };
        if self.closed.contains(team_id)
            || !is_finished(team)
            || self.after_merge_question_open(team_id)
            || self.produced_list_question_open(team_id)
        {
            return Ok(());
        }
        match team.acceptance().cloned() {
            None | Some(Acceptance::Accepted { .. }) => {}
            Some(Acceptance::Checking { .. }) => return Ok(()),
            Some(Acceptance::Failed { next_look, .. })
                if Timestamp::now(&self.parts.clock)? < next_look
                    && !self.watch.acceptance_question_deferred.contains(team_id) =>
            {
                return Ok(());
            }
            Some(Acceptance::Pending | Acceptance::Failed { .. }) => return self.look_acceptance(team_id, look).await,
        }
        let transitions = closing_transitions(team);
        let has_bus = team.crew().coordinator().is_some();
        let lead = team
            .crew()
            .roster()
            .first()
            .map(|(_, member)| member.task().clone())
            .ok_or_else(|| OwnerError::LostTeam { team: team_id.clone() })?;
        let now = Timestamp::now(&self.parts.clock)?;
        let context = self.notice_context_for(&lead, now, None, None)?;
        let notification = team_done_notification(&self.parts.team_texts, team, &context)?;
        for (task, status) in transitions {
            self.move_to(&task, team_id, status, &mut look.events)?;
            look.changed = true;
        }
        // The work of a list without items is not published: the human is told before its round ends.
        self.tell_of_unpublished_work(team_id).await;
        // The round of the whole work of a list without items, which nothing merges, ends with the team.
        let now = Timestamp::now(&self.parts.clock)?;
        self.abandon_open_rounds(team_id, now, look)?;
        // The snapshots of the rounds that ended go before the team's end is recorded: their git calls are journalled in
        // the history, and a team that is closed leaves its home untouched.
        self.flush_checkpoints().await;
        let waiting_reviewers: Vec<TaskId> = self
            .parts
            .state
            .team(team_id)
            .map(|found| {
                found
                    .reviewers()
                    .iter()
                    .filter(|member| member.status() == TaskStatus::Waiting)
                    .map(|member| member.task().clone())
                    .collect()
            })
            .unwrap_or_default();
        for task in waiting_reviewers {
            self.move_to(&task, team_id, TaskStatus::Done, &mut look.events)?;
            look.changed = true;
        }
        if has_bus {
            self.outbox.push_back(Outbound {
                team: team_id.clone(),
                job: BusJob::Finish,
            });
        }
        self.closed.insert(team_id.clone());
        let rounds = self.parts.state.team(team_id).map_or_else(Vec::new, |found| {
            found.rounds().iter().map(|round| round.id().clone()).collect()
        });
        self.record_event_at(now, team_id, rounds, HistoryEvent::TeamEnded {});
        let located = self.locate(&lead)?;
        let now = Timestamp::now(&self.parts.clock)?;
        self.notify(now, &located, &lead, notification);
        tracing::info!(
            event = LogEvent::TeamChanged.as_str(),
            team = %team_id,
            change = "closed",
            "a team is finished and closed"
        );
        Ok(())
    }
}

/// Why the branch of an item cannot be started in the worktree of a member.
#[derive(Debug, thiserror::Error)]
enum SwitchError {
    /// The worktree is not a path git can be run in.
    #[error("the worktree {path:?} cannot be used")]
    Path {
        /// The path.
        path: std::path::PathBuf,
        /// What is wrong with it, if the text was refused.
        source: Option<agent_core::config::InvalidValue>,
    },
    /// The worktree directory is missing or not a directory.
    #[error("the worktree {path:?} is missing")]
    MissingWorktree {
        /// The path.
        path: std::path::PathBuf,
        /// OS failure if inspecting the directory failed.
        source: Option<std::io::Error>,
    },
    /// Git refused.
    #[error("git cannot start the branch")]
    Git(#[source] GitError),
}

/// What [`Owner::switch_branch`] did to the worktree of a member.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SwitchStep {
    /// The worktree is on the branch of the item.
    Switched,
    /// The worktree has an unfinished revert or cherry-pick with changes of the run before: nothing was switched.
    Kept(PickKind),
}

/// The name of a revert or cherry-pick in the log fields.
fn pick_name(kind: PickKind) -> &'static str {
    match kind {
        PickKind::Revert => "revert",
        PickKind::CherryPick => "cherry-pick",
    }
}

/// The git of the checkout of a request, as `agent` commits.
fn checkout_git(
    factory: &agent_runtime::git::task::TaskGit,
    config: &Config,
    request: &RunRequest,
    agent: &AgentName,
) -> Git {
    factory.checkout(request.checkout.clone(), CommitIdentity::for_agent(config.git(), agent))
}

/// The refusal of a request that does not form a team; what the daemon got wrong is logged, and the client is told
/// only that.
fn refusal_of(error: &FormError) -> Failure {
    let failure = error.failure();
    if failure.kind == FailureKind::Internal {
        tracing::error!(
            event = LogEvent::TeamNotStarted.as_str(),
            error = %error_chain(error),
            "a team cannot be formed"
        );
    }
    failure
}

/// Logs that the team `team`, which the daemon formed, is not started because of `error`, as `what` says.
fn log_not_started(team: &TeamId, error: &str, what: &str) {
    tracing::error!(event = LogEvent::TeamNotStarted.as_str(), team = %team, error, "{what}");
}

/// The checks a team holds for, from the failed `records`.
fn hold_checks(records: &[StageCheckRecord]) -> Vec<StartHoldCheck> {
    records
        .iter()
        .filter(|record| record.outcome != StageCheckOutcome::Passed)
        .map(|record| StartHoldCheck {
            name: record.check.clone(),
            outcome: record.outcome,
        })
        .collect()
}

/// Logs that a git read of `lead`'s repository for a held team's start checks failed, and gives `None`.
fn warn_held_git(team: &TeamId, lead: &Lead, error: &dyn std::error::Error, what: &str) -> Option<CommitId> {
    tracing::warn!(
        event = LogEvent::GitCallFailed.as_str(),
        team = %team,
        task = %lead.task,
        error = %error_chain(error),
        "{what}"
    );
    None
}

/// Logs that a held team's retried `before_task_starts` checks wait again.
fn warn_hold_retry(team: &TeamId, task: &TaskId, error: &str, what: &str) {
    tracing::warn!(
        event = LogEvent::DaemonTaskFailed.as_str(),
        team = %team,
        task = %task,
        operation = "start_hold_retry",
        error,
        "{what}"
    );
}

/// `now` plus `minutes`, refused when it leaves the range a timestamp records.
fn later(now: Timestamp, minutes: Minutes) -> Result<Timestamp, agent_core::state::InvalidTimestamp> {
    let span = time::Duration::minutes(i64::from(minutes.whole_minutes()));
    Timestamp::from_utc(now.as_utc().saturating_add(span))
}

/// An internal failure with `message`.
fn internal(message: &str) -> Failure {
    Failure {
        kind: FailureKind::Internal,
        message: message.to_owned(),
    }
}

/// The refusal for a git that failed: what was being done, and what git said.
fn git_failure(what: &str, error: &GitError) -> Failure {
    Failure {
        kind: FailureKind::Internal,
        message: format!("{what}: {}", error_chain(error)),
    }
}

/// Whether an error of the bus may pass: a bus that is not there, is slow or has trouble with its files is tried again;
/// one that refuses the request itself is not.
pub(super) fn is_transient(error: &AgentBusError) -> bool {
    matches!(
        error.class(),
        None | Some(FailureClass::Storage | FailureClass::Process | FailureClass::Unclassified)
    )
}

/// Logs the transitions that `form` already applied and the successful state save has now made durable.
fn log_initial_lifecycle(formed: &Formed) {
    let team = &formed.team;
    for round in team.rounds() {
        let span = tracing::error_span!("round", team = %team.id(), rounds = %round.id());
        let _entered = span.enter();
        tracing::info!(
            event = LogEvent::RoundChanged.as_str(),
            team = %team.id(),
            round = %round.id(),
            change = "opened",
            item = ?round.item(),
            "a round is opened"
        );
    }
    for progress in team.items() {
        let ItemPhase::InProgress { assignee, .. } = progress.phase() else {
            continue;
        };
        let Some(round) = team.round_of(progress.id()) else {
            continue;
        };
        let Some(workspace) = formed.workspaces.iter().find(|workspace| workspace.agent == *assignee) else {
            continue;
        };
        let span = tracing::error_span!(
            "item_assign",
            team = %team.id(),
            rounds = %round.id(),
            task = %workspace.task
        );
        let _entered = span.enter();
        tracing::info!(
            event = LogEvent::ItemPhaseChanged.as_str(),
            item = %progress.id(),
            phase = "in_progress",
            member = %assignee,
            "an item is given to a member"
        );
    }
}

/// The events of a new team: its rounds, which were opened with it, and the items it starts with — those that have a
/// member already.
///
/// # Errors
/// [`OwnerError::LostRound`] for an item that has started and has no round: a mistake of the daemon.
fn started_events(team: &agent_core::state::Team) -> Result<Vec<EventKind>, OwnerError> {
    let mut events: Vec<EventKind> = team
        .rounds()
        .iter()
        .map(|round| EventKind::RoundOpened {
            team: team.id().clone(),
            round: round.id().clone(),
            item: round.item(),
        })
        .collect();
    for progress in team
        .items()
        .iter()
        .filter(|progress| progress.status() != ItemStatus::Pending && progress.status() != ItemStatus::Done)
    {
        let round = team
            .round_of(progress.id())
            .ok_or_else(|| OwnerError::LostRound {
                team: team.id().clone(),
                item: progress.id(),
            })?
            .id()
            .clone();
        events.push(EventKind::ItemStatus {
            team: team.id().clone(),
            item: progress.id(),
            round,
            status: progress.status(),
        });
    }
    Ok(events)
}

/// The change of the request `request` to `status`, for the bus, with the task of the worker that serves it.
fn request_update(request: RequestId, status: DelegationStatus, task: Option<TaskId>) -> BusJob {
    BusJob::Answer {
        request,
        update: DelegationUpdate {
            status: Some(status),
            task,
            summary: None,
        },
    }
}

/// What a finished request is for the bus: the request closed with its result, and the requester told; `texts` word
/// a failure.
fn answer_jobs(
    texts: &TeamPrompts,
    served: &Served,
    outcome: RequestOutcome,
) -> Result<Vec<BusJob>, NoticeRenderError> {
    let (status, summary, notice) = match outcome {
        RequestOutcome::Done { summary } => (
            DelegationStatus::Done,
            summary.clone(),
            BusNotice::HelperResult {
                request: served.request,
                worker: served.worker.clone(),
                summary,
            },
        ),
        RequestOutcome::Failed { how, said } => {
            let reason = failure_reason(texts, how, said.as_deref())?;
            (
                DelegationStatus::Failed,
                reason.clone(),
                BusNotice::HelperFailed {
                    request: served.request,
                    worker: served.worker.clone(),
                    reason,
                },
            )
        }
    };
    Ok(vec![
        BusJob::Answer {
            request: served.request,
            update: DelegationUpdate {
                status: Some(status),
                task: None,
                summary: Some(summary),
            },
        },
        BusJob::Tell {
            to: served.requester.clone(),
            notice,
        },
    ])
}

/// An unfulfilled workspace release obligation after dispatch failure.
#[derive(Debug, Clone)]
pub(in crate::daemon::owner) struct CleanupObligation {
    pub(in crate::daemon::owner) requester_git: Git,
    pub(in crate::daemon::owner) workspace: RequestWorkspace,
}

#[cfg(test)]
pub(in crate::daemon::owner) mod tests;

#[cfg(test)]
#[path = "teams/tests/findings.rs"]
mod findings_tests;

#[cfg(test)]
#[path = "teams/tests/assignment_reopen.rs"]
mod assignment_reopen_tests;

#[path = "outside_round_pool.rs"]
mod outside_round_pool;
