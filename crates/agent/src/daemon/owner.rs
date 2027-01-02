//! The owner of the state: the one task that reads and changes it.
//!
//! Everything that wants the state asks the owner through a channel (CON-3): the connections of the socket for their
//! requests, the engine tasks through their results. The owner answers requests, starts a run for every queued task,
//! applies the end of each run to its task, wakes paused tasks when their time comes and publishes what happens as
//! events. A state it cannot save ends the daemon: models must not go on working with a state that is not kept.

mod acceptance;
#[cfg(test)]
mod account_pick_tests;
#[cfg(test)]
mod account_queue_tests;
#[cfg(test)]
mod account_run_tests;
mod accounts;
mod add;
mod answers;
mod base;
mod bound;
mod briefing;
mod bus_records;
mod busy;
mod census;
mod check_checkout;
mod checkpoint;
mod cli_settings;
mod commit_reminder;
pub(super) use self::commit_reminder::CommitLooks;
mod context_reminder;
mod controls;
mod disk;
#[cfg(test)]
mod drain_tests;
mod findings;
#[cfg(test)]
mod fixture;
mod gate;
mod git_memo;
mod held_handover;
#[cfg(test)]
mod held_handover_tests;
mod history;
#[cfg(test)]
mod hold_tests;
mod holds;
mod human_messages;
mod idle;
mod investigation_delivery;
#[cfg(test)]
mod investigation_delivery_tests;
#[cfg(test)]
mod investigation_failure_tests;
mod investigations;
mod item_branch;
mod itemless_work;
mod job_checkpoint;
mod last_step;
#[cfg(test)]
mod launch_tests;
mod merged_snapshots;
mod outside_round;
mod owned_request;
mod plan;
#[cfg(test)]
mod plan_rules_tests;
mod plan_told;
mod pool_wait;
mod question_files;
#[cfg(test)]
mod reader_profile_tests;
#[cfg(test)]
mod reading_tests;
mod readings;
#[cfg(test)]
mod refusal_fix_tests;
mod reminder;
mod removal;
#[cfg(test)]
mod replacement_rules_tests;
#[cfg(test)]
mod repo_rules_tests;
mod request_end;
mod resource_run;
mod restart_check;
#[cfg(test)]
mod restart_check_tests;
mod returned;
mod reviewer_head;
mod room;
mod round_limit;
mod round_state;
mod rounds;
#[cfg(test)]
mod rules_investigations_tests;
mod seed_plan;
mod session_account;
mod shares;
mod shift;
#[cfg(test)]
mod shutdown_tests;
mod snapshots;
mod solo_split;
mod split;
mod stage_output;
pub(crate) mod start;
#[cfg(test)]
mod stop_log;
mod swap;
mod takeover;
mod teams;
pub(in crate::daemon) mod test_lock;
mod tier_questions;
mod unasked;
mod unhold;
#[cfg(test)]
mod unhold_tests;
mod verify_cleanup;
mod wakes;
mod worker_quality;
mod worker_requests;
mod worker_result;
mod worker_seconds;
#[cfg(test)]
mod worker_seconds_tests;
mod worker_steps;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::num::{NonZeroU32, NonZeroUsize};
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use agent_core::cli::SessionId as CliSessionId;
use agent_core::config::{
    AbsolutePath, AccountName, Config, InvalidValue, Replacement, SupervisorName, WorkerSettings,
};
use agent_core::decide::account_slot::{AccountFull, AccountSlot, slot_of};
use agent_core::decide::control::{Authority, DecidedBy};
use agent_core::decide::ladder::{LadderStep, Renewals, Trouble, next_step};
use agent_core::decide::limit::{Decision, Limit, Refusal, decide, next_refusals};
use agent_core::decide::no_tool_call::{AfterFailedWithoutTool, after_failed_without_tool};
use agent_core::decide::outcome::{AfterTurnLimit, after_turn_limit, consecutive_turn_limits};
use agent_core::decide::replacement::ReplacementMode;
use agent_core::decide::slot::{Going, Queued, busy_run, limit_for, runs_going};
use agent_core::decide::visible::RunPermit;
use agent_core::history::{CheckpointCause, HistoryEvent, RunWhy};
use agent_core::hostctl::RateLimit;
use agent_core::ids::{AgentName, GenerateIdError, InvalidName, RoomRequestId, RoundId, RunId, TaskId, TeamId};
use agent_core::kinds::{CliKind, Role, Tier};
use agent_core::local_time::Zone;
use agent_core::log::LogEvent;
use agent_core::prompt::{TeamPrompt, Variables, VariablesError};
use agent_core::task_list::ShareId;

use agent_core::protocol::{
    AcceptanceSummary, Client, Command, ControlRequest, Event, EventKind, Failure, FailureKind, PlanStepSummary, Reply,
    RoundDetail, RoundTask, Target, TeamSummary, mark_runs_elsewhere,
};
use agent_core::sandbox::TeammatePlaces;
use agent_core::state::{
    BeginRunError, CloseRoundError, CommitId, InvalidTimestamp, NewRun, Outage, Participant, PlanReason, Question,
    QuestionError, RoomAuthor, RoomId, RunEnd, RunError, SessionId, State, StateOpenRoundError, StopCause, Team,
    Timestamp,
};
use agent_core::status::{InvalidTransition, RunOutcome, TaskStatus};
use agent_runtime::agentbus::{AgentBus, AgentBusError, InvTransition, MemberState, Outgoing, Recipient};
use agent_runtime::clock::SharedClock;
use agent_runtime::disk::GIBIBYTE;
use agent_runtime::harness_prompts::HarnessPrompts;
use agent_runtime::history::{History, Reader, Scoped, log_decision};
use agent_runtime::notify::Notification;
use agent_runtime::prompts::PromptLoader;
use agent_runtime::questions_prompts::QuestionsPrompts;
use agent_runtime::run::serena::DueReminder;
use agent_runtime::run::{
    FinishedRun, Progress, RunEngine, RunError as EngineError, RunJob, RunVerdict, SandboxRunContext, WatchdogHold,
};
use agent_runtime::settings::Settings;
use agent_runtime::store::{StateStore, StoreError};
use agent_runtime::team_prompts::TeamPrompts;
use rand::rngs::StdRng;
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio::task::{Id as JoinId, JoinError, JoinSet};
use tokio::time::MissedTickBehavior;
use tokio_util::sync::CancellationToken;
use tracing::Instrument;

use self::answers::AnswerSource;
use self::briefing::{Briefed, LastMessage};
use self::busy::OwnerStep;
pub(crate) use self::rounds::{Pulls, PullsError};
use self::start::{Context, Plan, StartProblem, next_number, plan, run_why};
use self::teams::{BUS_SENDER, Outbound, Served};
use super::control::{Halt, Steer, after_halt, halted_status};
use super::gate::GateQueue;
use super::history::health_to_tell;
use super::notice::{AccountPausedNotice, Notice, NoticeContext, TaskWords, item_line};
use super::notifier::Delivery;
use super::questions;
use super::questions::watch::{Report, Saves, Watcher};
use super::recovery::{AfterCut, RecoveryError, after_cut, interrupted_status, open_round_of, recover_with_config};
use super::resources::Board;
use super::settle::{Settled, limit_of, settle};
use super::team::{AssignmentError, DoneNoticeError, NoticeRenderError, Why};
use agent_runtime::process::error_chain;

/// How many runs may go at once.
pub(super) const MAX_RUNS: NonZeroUsize = NonZeroUsize::new(16).unwrap();

/// How many messages may wait for the owner.
pub(super) const INBOX: usize = 64;

/// Scan activity once a minute, avoiding Git queries on every owner message.
const IDLE_SCAN_SECONDS: i64 = 60;

/// Seconds between successful heartbeat writes; a failed write is retried on the next owner tick.
const HEARTBEAT_SECONDS: i64 = 60;

/// How many idle removals one scan may attempt, successful or refused.
///
/// Each removal stops runs, deletes worktrees and talks to the bus while the owner loop, the socket and every
/// decision wait on it; after a burst of idle teams (a restart) the rest of the due teams are left to the scans
/// that follow, the idlest first.
pub(super) const IDLE_REMOVALS_PER_SCAN: usize = 3;

/// How many events a subscriber may fall behind before it is let go.
pub(super) const EVENT_BACKLOG: usize = 1024;

/// Seconds in a minute, for the notice of a hang.
const SECS_PER_MINUTE: u64 = 60;

/// The longest lease a waiting restart can ask for: at most two minutes, so a helper that stops asking ends the drain by
/// itself.
const DRAIN_MAX_SECONDS: u64 = 120;

/// What a connection asks of the owner.
#[derive(Debug)]
pub(super) enum Message {
    /// A request, to answer.
    Request {
        /// Who asks.
        client: Client,
        /// What it asks.
        command: Command,
        /// The authority granted by the connection's gate.
        authority: Authority,
        /// Where the answer goes.
        reply: oneshot::Sender<Result<Reply, Failure>>,
    },
    /// An answer request whose split interpretation accompanies the ordinary reply.
    Answer {
        /// Who supplies the answers.
        client: Client,
        /// The answers to record.
        request: agent_core::protocol::AnswerRequest,
        /// The authority granted by the connection's gate.
        authority: Authority,
        /// Where the ordinary reply and optional split interpretation go.
        reply: oneshot::Sender<Result<(Reply, Option<String>), Failure>>,
    },
    /// A stop request whose acknowledgement accompanies the ordinary reply.
    Stop {
        /// Who asks.
        client: Client,
        /// What it asks.
        request: ControlRequest,
        /// The authority granted by the connection's gate.
        authority: Authority,
        /// Where the ordinary reply and optional acknowledgement go.
        reply: oneshot::Sender<Result<(Reply, Option<String>), Failure>>,
    },
    /// Checks known room retention refusals before dispatching a supervisor change.
    CheckAction {
        /// Authenticated author whose permission has already been checked.
        by: agent_core::ids::SupervisorName,
        /// The permitted changing request, retained when agreement is needed.
        command: Command,
        /// A stored proposal, or permission to dispatch immediately.
        reply: oneshot::Sender<Result<Option<agent_core::state::ProposalId>, Failure>>,
    },
    /// A final authenticated supervisor outcome to retain before its socket response.
    RecordAction {
        /// The summary; the shared room redactor masks it before retention.
        text: String,
        /// Acknowledges persisted history and state.
        reply: oneshot::Sender<Result<Reply, Failure>>,
    },
    /// A subscription: the teams as they are, and the events from then on.
    Subscribe {
        /// The team to follow; every team when `None`.
        team: Option<TeamId>,
        /// Where the teams and the events go.
        reply: oneshot::Sender<(Vec<TeamSummary>, broadcast::Receiver<Event>)>,
    },
}

/// The task that carried out a run panicked or was cancelled: the run's end is not known.
#[derive(Debug, thiserror::Error)]
#[error("the task of the run failed")]
struct RunTaskFailed(#[source] JoinError);

/// Why the owner stopped with an error: something it cannot go on without.
#[derive(Debug, thiserror::Error)]
pub(crate) enum OwnerError {
    /// A room message could not be retained before changing state.
    #[error("cannot retain room message")]
    Room(#[from] agent_runtime::history::RoomAppendError),
    /// A carrying-run credential could not be generated.
    #[error(transparent)]
    RoomToken(#[from] agent_runtime::control_tokens::TokenError),
    /// The selected strict profile could not be retained with its run.
    #[error("cannot retain strict run profile")]
    StrictProfile(#[source] Box<agent_runtime::run::RunError>),
    /// The first run could not create its task-authored worker plan.
    #[error("cannot seed worker plan")]
    SeedPlan(#[from] seed_plan::SeedPlanError),
    /// A marked plan step cannot be read, submitted or retained.
    #[error("cannot process automatic worker steps")]
    WorkerSteps(#[from] worker_steps::WorkerStepsError),
    /// The approved tip of a stage question could not be compared with its merge result.
    #[error("cannot compare the tips of a stage question")]
    StageTips(#[source] rounds::StageTipsError),
    /// The durable outside-round notification claim could not be read or retained.
    #[error("cannot retain outside-round notice claim")]
    OutsideRoundNotice(#[from] agent_runtime::outside_round_notice::NoticeError),
    /// Durable worker ownership could not be retained.
    #[error("cannot retain worker request ownership")]
    RequestRecovery(#[from] agent_runtime::worker_request::recovery::StoreError),
    /// The bus could not record ownership or settlement.
    #[error("cannot change owned worker request")]
    RequestBus(#[from] agent_runtime::agentbus::AgentBusError),
    /// The worker workspace could not be snapshotted before handoff.
    #[error("cannot retain worker request snapshot")]
    RequestSnapshot(#[source] agent_runtime::git::GitError),
    /// Worker workspace identity could not be retained.
    #[error("cannot retain worker workspace identity")]
    RequestWorkspace(#[from] agent_runtime::request_workspace::WorkspaceError),
    /// Another execution owns the claimed request.
    #[error("worker request ownership changed before launch")]
    RequestOwnership,
    /// A gate answer task failed before its completion could be recorded.
    #[error("cannot settle a gate answer")]
    GateAnswer(#[source] JoinError),
    /// A stage answer task failed before its completion could be recorded.
    #[error("cannot settle a stage answer")]
    StageAnswer(#[source] JoinError),
    /// A background census comparison ended before it could return its result.
    #[error("cannot settle a census comparison")]
    CensusJoin(#[source] JoinError),
    /// The words that name a task in a notification cannot be made.
    #[error("cannot make the words of a notification")]
    TaskWords(#[from] super::notice::TaskWordsError),
    /// A second opinion cannot be scheduled or retained.
    #[error(transparent)]
    Opinion(#[from] rounds::OpinionDaemonError),
    /// A delivery claim cannot be recorded or its refusal rendered.
    #[error(transparent)]
    Delivery(#[from] rounds::DeliveryDaemonError),
    /// Findings could not be retained before a correction run.
    #[error("cannot prepare fix response findings")]
    FixFindings(#[source] rounds::SectionError),
    /// A fix response correction cannot be rendered.
    #[error("cannot render fix response correction")]
    FixResponse(#[from] rounds::ResponseTextError),
    /// The permanent finding numbers have been used up.
    #[error("cannot number review findings")]
    FindingNumbers(#[from] agent_core::state::FindingNumbersExhausted),
    /// The durable produced-list send-back record could not be read or written.
    #[error(transparent)]
    ProducedSentBack(#[from] rounds::ProducedSentBackError),
    /// A team notice of a busy hand-over cannot be constructed.
    #[error(transparent)]
    BusyNotice(#[from] takeover::BusyNoticeError),
    /// The start of a task's busy wait cannot be recorded.
    #[error("cannot record the start of a busy wait")]
    StartWaiting(#[from] agent_core::state::StartWaitingError),
    /// The state refuses to give a task whose runs went bad to the agent `[replacement]` chose.
    #[error("task {task} cannot be handed to another agent")]
    HandOver {
        /// The task.
        task: TaskId,
        /// What the state refused.
        source: agent_core::state::HandOverError,
    },
    /// An item of a task that was handed over cannot be given to the agent that took the task over.
    #[error("item {item} of task {task} cannot be given to the agent that took the task over")]
    Reassign {
        /// The task.
        task: TaskId,
        /// The item.
        item: agent_core::ids::ItemId,
        /// What the state refused.
        source: agent_core::state::NotWorkedOn,
    },
    /// The state refuses a rejection of an item by its lead.
    #[error("the rejection of item {item} cannot be recorded")]
    Rejection {
        /// The item.
        item: agent_core::ids::ItemId,
        /// What the state refused.
        source: agent_core::state::RejectionError,
    },
    /// The request of a worker whose run ended cannot be kept or read.
    #[error(transparent)]
    WorkerRequest(#[from] agent_runtime::worker_request::PendingError),
    /// The durable outcome of an observed worker run cannot be read.
    #[error(transparent)]
    RequestOutcome(#[from] agent_runtime::run::outcome::OutcomeError),
    /// The state cannot be saved.
    #[error("the state cannot be saved")]
    Store(#[from] StoreError),
    /// The clock gives a time that cannot be recorded.
    #[error("the clock gives a time that cannot be recorded")]
    Clock(#[from] InvalidTimestamp),
    /// Recovery on start failed.
    #[error("cannot recover the state")]
    Recovery(#[from] RecoveryError),
    /// The new session of a task for its overdue round cannot be begun and recorded: the task has no run to begin it after,
    /// or no renewals to store the round with (the round is stored on the member, which needs its renewals).
    #[error("the overdue round of task {task} cannot be recorded: no new session can begin for it")]
    OverdueRoundUnrecorded {
        /// The task.
        task: TaskId,
    },
    /// The renewal of a task that the ladder starts in a new session cannot be recorded.
    #[error("the ladder's new session cannot be recorded")]
    Renewal(#[from] agent_core::state::RenewTaskError),
    /// The base-gate fix of an approved item cannot be recorded: the item is no longer approved, or its pass has no number.
    #[error("the base-gate fix of an approved item cannot be recorded")]
    BaseGateFix(#[from] agent_core::state::StartBaseGateFixError),
    /// The end of the pause of an account cannot be computed.
    #[error("the pause of an account cannot be computed")]
    AccountPause(#[from] agent_core::decide::outcome::ClassifyError),
    /// The pause of an account that was found paused is not in the state.
    #[error("the pause of account {account} is not in the state")]
    LostAccountPause {
        /// The account whose pause is missing.
        account: agent_core::config::AccountName,
    },
    /// A task that must be in the state is not.
    #[error("task {task} is not in the state")]
    LostTask {
        /// The task.
        task: TaskId,
    },
    /// A change of the status of a task is not allowed.
    #[error("the status of task {task} cannot be changed")]
    Status {
        /// The task.
        task: TaskId,
        /// What the state said.
        source: InvalidTransition<TaskStatus>,
    },
    /// A run of a task cannot be recorded.
    #[error("the run of task {task} cannot be recorded")]
    Run {
        /// The task.
        task: TaskId,
        /// What the state said.
        source: RunError,
    },
    /// An approved split cannot be activated.
    #[error("cannot activate the approved split")]
    Split(#[from] agent_core::state::ActivateSplitError),
    /// A coordinator's split proposal could not be processed.
    #[error("cannot process the split proposal")]
    Proposal(#[from] split::ProposalError),
    /// An absent capability cannot be asked of the human.
    #[error("cannot ask about missing team capability")]
    TierQuestion(#[from] tier_questions::TierQuestionError),
    /// Questions cannot be recorded.
    #[error("the questions of task {task} cannot be recorded")]
    Question {
        /// The task.
        task: TaskId,
        /// What the state said.
        source: QuestionError,
    },
    /// A run cannot be recorded in the state with its rounds.
    #[error("the run of task {task} cannot be recorded with its rounds")]
    BeginRun {
        /// The task.
        task: TaskId,
        /// What the state said.
        source: BeginRunError,
    },
    /// A round cannot be opened.
    #[error("a round of team {team} cannot be opened")]
    OpenRound {
        /// The team.
        team: TeamId,
        /// What the state said.
        source: StateOpenRoundError,
    },
    /// A round cannot be closed.
    #[error("the round {round} cannot be closed")]
    CloseRound {
        /// The round.
        round: RoundId,
        /// What the state said.
        source: CloseRoundError,
    },
    /// The abandoned rounds of a team cannot be reopened: the state refused one it had selected.
    #[error("the abandoned rounds of team {team} cannot be reopened")]
    ReopenRounds {
        /// The team.
        team: TeamId,
        /// What the state said, naming the round it refused.
        source: agent_core::state::ReopenRoundError,
    },
    /// An item that has started has no round.
    #[error("item {item} of team {team} has no round")]
    LostRound {
        /// The team.
        team: TeamId,
        /// The item.
        item: agent_core::ids::ItemId,
    },
    /// The ID of a round cannot be made.
    #[error("the ID of a round cannot be made")]
    RoundId(#[from] GenerateIdError),
    /// Every ID drawn for a round was used already.
    #[error("no round ID could be drawn that the state does not have")]
    NoFreeRoundId,
    /// A round selected for recovery is no longer present.
    #[error("cannot recover missing round {round} of team {team}")]
    MissingWakeRound {
        /// The team whose round was selected.
        team: TeamId,
        /// The selected round.
        round: RoundId,
    },
    /// A session ID is not valid.
    #[error("a session ID is not valid")]
    Session(#[from] InvalidValue),
    /// The question rounds of a task are used up.
    #[error("task {task} has no number of questions left")]
    QuestionNumbers {
        /// The task.
        task: TaskId,
    },
    /// A run ended that the owner did not start.
    #[error("the run task {id} is not one the owner started")]
    UnknownRun {
        /// The task's ID in the runtime.
        id: JoinId,
    },
    /// A batch of command checks ended that the owner did not start.
    #[error("the command check task {id} is not one the owner started")]
    UnknownCheck {
        /// The task's ID in the runtime.
        id: tokio::task::Id,
    },
    /// A name in the state is not an agent name.
    #[error("a name in the state is not an agent name")]
    Name(#[from] InvalidName),
    /// The assignments of a team cannot be decided or recorded.
    #[error("the assignments of team {team} cannot be decided")]
    Assign {
        /// The team.
        team: TeamId,
        /// What went wrong.
        source: AssignmentError,
    },
    /// The outcome of a review cannot be recorded.
    #[error("the outcome of a review of item {item} of team {team} cannot be recorded")]
    Review {
        /// The team.
        team: TeamId,
        /// The item.
        item: agent_core::ids::ItemId,
        /// What the state said.
        source: agent_core::state::SubmitReviewError,
    },
    /// The pull requests of a team cannot be decided.
    #[error("the pull requests of team {team} cannot be decided")]
    Publications {
        /// The team.
        team: TeamId,
        /// What went wrong.
        source: crate::daemon::pr::PlanError,
    },
    /// A team that must be in the state is not.
    #[error("team {team} is not in the state")]
    LostTeam {
        /// The team.
        team: TeamId,
    },
    /// An item that must be in a team is not.
    #[error("item {item} is not in team {team}")]
    LostItem {
        /// The team.
        team: TeamId,
        /// The item.
        item: agent_core::ids::ItemId,
    },
    /// An item cannot be given to a member.
    #[error("item {item} of team {team} cannot be given to a member")]
    Item {
        /// The team.
        team: TeamId,
        /// The item.
        item: agent_core::ids::ItemId,
        /// What the state said.
        source: agent_core::state::AdvanceError,
    },
    /// What a member's run ending tells the others cannot be made.
    #[error("what a run's end tells the team cannot be made")]
    Told(#[from] super::team::NoticeError),
    /// A message for the bus cannot be made from its text.
    #[error("a message for the bus cannot be made")]
    Notice(#[from] NoticeRenderError),
    /// A supervisor allowance notice could not be prepared before applying its answer.
    #[error("cannot prepare supervisor allowance notice for task {task}")]
    SupervisorAllowanceNotice {
        /// The task whose checks remain unanswered.
        task: TaskId,
        /// Why the rendered text cannot be a notification.
        source: agent_runtime::notify::InvalidNotification,
    },
    /// The notification that a team is finished cannot be made.
    #[error("the notification that a team is finished cannot be made")]
    TeamDone(#[from] DoneNoticeError),
    /// The question about publication cannot be prepared or written.
    #[error(transparent)]
    PublishQuestion(#[from] rounds::PublishQuestionError),
    /// A leftover or stopping command check could not be cleaned up.
    #[error(transparent)]
    PlanCheckCleanup(#[from] plan::PlanCheckCleanupError),
    /// Existing step judgements in `history.db` could not be read.
    #[error(transparent)]
    PlanJudgementsRead(#[from] plan::PlanJudgementsError),
    /// Preparing the investigation worktree failed.
    #[error("cannot prepare the investigation worktree")]
    InvestigationWorkspace(#[source] rounds::InvestigationWorkspaceError),
    /// Resolving or detaching the investigation revision failed.
    #[error("cannot resolve or detach the investigation revision")]
    InvestigationGit(#[source] agent_runtime::git::GitError),
    /// The investigator task could not be added to its team.
    #[error("cannot add the investigator task")]
    InvestigationMember(#[source] agent_core::state::AddReviewerError),
    /// A record file could not be written.
    #[error("the record file {path} cannot be written")]
    WriteRecord {
        /// The path.
        path: PathBuf,
        /// The error.
        source: std::io::Error,
    },
    /// The marker that keeps the kind of an agent stage check cannot be written or read.
    #[error("the marker of an agent stage check at {path} cannot be written or read")]
    StageAgentMarker {
        /// The marker file.
        path: PathBuf,
        /// The error.
        source: std::io::Error,
    },
    /// A team prompt could not be rendered.
    #[error("cannot render a team prompt")]
    TeamText(#[from] agent_runtime::team_prompts::RenderTeamTextError),
    /// The recovery chat of a round cannot be rendered.
    #[error("cannot render the recovery chat of a round")]
    RoundWakeText(#[from] agent_runtime::autopilot_prompts::RenderAutopilotTextError),
    /// The question to the human after a second overdue of a round cannot be written.
    #[error("the question after a second overdue of a round cannot be written")]
    OverdueQuestion(#[from] last_step::LastStepQuestionError),
    /// A variable of a template is not valid.
    #[error("a variable of a template is not valid")]
    Variable(#[from] VariablesError),
    /// The bus refused a message of the harness.
    #[error("the bus refused a message of the harness")]
    Bus {
        /// What the bus said.
        source: AgentBusError,
    },
    /// The state refused a change of a share that the team look had decided.
    #[error("cannot change a share of team {team}")]
    Share {
        /// The team.
        team: TeamId,
        /// Why the state refused the change.
        source: agent_core::state::ShareError,
    },
}

/// Answers a request's client, logging a refusal and a connection that closed before the answer.
fn deliver_answer(reply: oneshot::Sender<Result<Reply, Failure>>, answer: Result<Reply, Failure>) {
    if let Err(ref failure) = answer {
        tracing::warn!(
            event = LogEvent::RequestRefused.as_str(),
            kind = ?failure.kind,
            reason = %failure.message,
            "a client request was refused"
        );
    }
    if reply.send(answer).is_err() {
        // The connection closed while its request waited: nobody is left to answer.
        tracing::debug!(
            event = LogEvent::PeerGone.as_str(),
            "the connection of a request closed before the answer"
        );
    }
}

/// What the owner is made of.
pub(super) struct OwnerParts {
    /// The store the state is saved in.
    pub(super) store: Arc<StateStore>,
    /// The state, as recovered.
    pub(super) state: State,
    /// The configuration and the secrets.
    pub(super) settings: Arc<Settings>,
    /// The run prompts.
    pub(super) texts: Arc<HarnessPrompts>,
    /// The texts of the teams.
    pub(super) team_texts: Arc<TeamPrompts>,
    /// The texts of the questions and their answers.
    pub(super) question_texts: Arc<QuestionsPrompts>,
    /// The rules.
    pub(super) rules: Arc<PromptLoader>,
    /// The bus of the home: the teams' members, their messages and their requests for workers.
    pub(super) bus: AgentBus,
    /// Where the questions files to open in VS Code go; `None` when the configuration does not ask for it.
    pub(super) opens: Option<mpsc::Sender<std::path::PathBuf>>,
    /// The engine that carries out runs.
    pub(super) engine: RunEngine,
    /// The clock.
    pub(super) clock: SharedClock,
    /// The source of the IDs.
    pub(super) rng: StdRng,
    /// Where the notifications go.
    pub(super) notices: mpsc::Sender<Delivery>,
    /// Where the events go.
    pub(super) events: broadcast::Sender<Event>,
    /// The zone of the host: the times the daemon writes for a person are shown in it, with the offset of each moment.
    pub(super) zone: Zone,
    /// How often paused tasks are looked at.
    pub(super) tick: Duration,
    /// The notifier that delivers notifications.
    pub(super) notifier: agent_runtime::notify::Notifier,
    /// Measurer of free disk space.
    pub(super) free_space: agent_runtime::disk::SharedFreeSpace,
}

/// What became of a run, for the owner to apply.
enum Outcome {
    /// The engine returned.
    Verdict(Box<RunVerdict>),
    /// The run could not be carried out, or its task failed; why, as text for the human.
    Failed(String),
}

/// The facts about a task that its team gives and that do not change while the owner works on it.
struct Located {
    /// The task's team.
    team: TeamId,
    /// The task's role.
    role: Role,
    /// The agent's name.
    agent: String,
}

/// What follows a run of a task that went bad: a step of the ladder, or who takes the task over when it has none left.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    /// The session the task had goes on.
    SameSession,
    /// The task starts in a new session of its agent.
    NewSession,
    /// Another agent holds the task now and starts it in a new session.
    HandedOver,
    /// The member's task stops and its lead is given the work.
    ToLead,
    /// Only the lead could take it, and its account is paused: the task is paused until the reset, not failed.
    Waits,
    /// Nobody takes it: the task fails and the human decides.
    Failed,
}

/// A run that went to its end, as its task is told of it.
struct Ended<'a> {
    /// The task.
    task: &'a TaskId,
    /// The facts about the task.
    located: &'a Located,
    /// When the run ended.
    now: Timestamp,
    /// What the end does to the task.
    settled: Settled,
    /// Whether the run did anything before it ended.
    progress: Progress,
    /// The run's end, as the classifier reported it: the decision after a `STATUS: FAILED` needs the real end, never a
    /// fabricated one.
    end: RunEnd,
    /// Whether the run recorded a step that calls a tool.
    used_tool: bool,
}

/// Where a member stands on the bus when its run reported `STATUS: EXCLUDED`.
#[derive(Debug, PartialEq, Eq)]
enum BusStanding {
    /// The bus lists the member in this state.
    Listed(MemberState),
    /// The run is not a member's, or the bus does not list the member.
    Absent,
    /// The bus or the agent's name could not be read.
    Unreadable {
        /// Why it could not be read, for the log.
        cause: String,
    },
}

impl BusStanding {
    /// The state as the log shows it: the `MemberState`, `absent` or `unreadable`.
    fn word(&self) -> String {
        match self {
            Self::Listed(state) => state.to_string(),
            Self::Absent => "absent".to_owned(),
            Self::Unreadable { .. } => "unreadable".to_owned(),
        }
    }

    /// Why the bus could not be read; empty when it was.
    fn cause(&self) -> &str {
        match self {
            Self::Unreadable { cause } => cause,
            Self::Listed(_) | Self::Absent => "",
        }
    }
}

/// Where the questions being recorded were written: by the run that ended, which wrote its own file, or by the harness,
/// which wrote the copy in the records itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum QuestionOrigin {
    /// The run that ended wrote the questions in its own file: they are read from there.
    Run,
    /// The harness wrote the questions into the records: that copy is the question.
    Harness,
}

/// How a questions file went.
enum Asked {
    /// The questions are recorded; the human is told when the file is not already answered.
    Recorded(Option<Notice>),
    /// The file cannot be used: its questions number, the parse or read error, and the failure notice.
    Unusable {
        /// The questions number that could not be read.
        number: NonZeroU32,
        /// Why the file could not be read or parsed.
        detail: String,
        /// The failure notice when the run is not sent back.
        notice: Notice,
    },
}

/// Request-run ownership and provider rotation, kept together off the owner's stack.
#[derive(Debug, Default)]
struct PoolDispatch {
    /// Latest pool run per repository, retained after request settlement and team removal.
    last_repo_runs: HashMap<agent_core::config::RepoName, base::RepositoryRun>,
    /// Initial pool attempts eligible to become available while any team round stays open.
    first_runs: BTreeSet<TaskId>,
    /// Original teams of request-owned runs, retained until settlement after requester removal.
    run_teams: HashMap<TaskId, TeamId>,
    /// Provider of the last successful pool dispatch; reset on restart.
    last_served_provider: Option<String>,
    /// Which worker served each provider last and which workers' last run failed; empty after a restart.
    turns: agent_core::decide::pool::Turns,
    /// When poor workers were last set; None after a restart so the first pool pass sets them.
    poor_checked: Option<Timestamp>,
    /// The requests whose note of the wait the daemon holds, with the task whose directory has it: the notes to take away
    /// when the request is no longer queued, whether or not the bus still lists it. Empty after a restart of the daemon.
    waits_noted: HashMap<agent_runtime::agentbus::RequestId, TaskId>,
    /// Whether the notes of waits on disk were looked through since the start of the daemon: the first pass takes away
    /// the notes of requests that ended while it was down, which `waits_noted` knows nothing of.
    waits_swept: bool,
}

/// Supervisor notification limits, kept off the owner's stack so that an owner held in a future does not grow.
#[derive(Debug, Default)]
struct SupervisorNotices {
    /// How many notices each supervisor sent in the last hour, for the daemon's notify path.
    by_name: HashMap<SupervisorName, RateLimit>,
}

/// The owner.
pub(super) struct Owner {
    /// What it is made of. Boxed: an owner is held by value in the futures of its callers, and clippy's `large_futures` limit
    /// would be exceeded by the new role memory without it.
    parts: Box<OwnerParts>,
    /// Start of this owner, excluding daemon downtime from automatic idle removal.
    started_at: time::UtcDateTime,
    /// Trusted hosted-bus inputs resolved before any run starts.
    bus_inputs: std::sync::Arc<Result<super::bus_host::Prepared, super::bus_host::HostError>>,
    /// Tasks whose hosted bus failed to start in their current run, shared with the runs that record it.
    bus_host_failures: std::sync::Arc<super::bus_host::HostFailures>,
    /// Shared daemon factory binding task worktree Git commands to recorded creation identities.
    pub(super) task_git: agent_runtime::git::task::TaskGit,
    /// Last removal attempt per team, limiting retries to the idle scan interval.
    idle_attempts: HashMap<TeamId, Timestamp>,
    /// Judgements still to skip before an unresolved notice is tried again, after a delivery missed its budget: a
    /// command that hangs is not run at every tick. Zero when no delivery is held back.
    notice_retry_skips: u32,
    /// The runs that are going.
    runs: JoinSet<Result<RunVerdict, EngineError>>,
    /// The task of each run that is going, by the run's task in the runtime.
    running: HashMap<JoinId, TaskId>,
    /// Execution identity retained until its join is settled.
    request_runs: HashMap<TaskId, RunId>,
    /// The tasks that have a run going.
    in_flight: HashSet<TaskId>,
    /// The queued tasks that wait for their agent to finish a run in another task; the wait is logged once per task.
    agent_waits: HashSet<TaskId>,
    /// Refusals of a member's worktree to take the branch of its item that were warned about: the task, the item and the
    /// cause. Kept until the task's branch is switched; after a daemon restart they are warned about again.
    switch_warnings: HashSet<(TaskId, agent_core::ids::ItemId, String)>,
    /// Investigation messages already warned about during this daemon lifetime.
    warned_investigation_deliveries: HashSet<(TeamId, std::num::NonZeroU32)>,
    /// Pending replacements already warned about during this daemon lifetime.
    warned_team_replaces: BTreeSet<agent_core::state::PendingTeamReplace>,
    /// The queued tasks that wait for their account to have room for another run; the wait is logged once per task, apart
    /// from the wait for the agent.
    account_waits: HashSet<TaskId>,
    /// When the drain asked by a waiting restart ends: while now is before it, the owner starts no new run. Held in
    /// memory only: a restart of the daemon ends it.
    drain_until: Option<Timestamp>,
    /// The queued tasks whose wait for a restart drain was logged, so that it is told once per task, apart from the
    /// waits for an agent and an account.
    drain_waits: HashSet<TaskId>,
    /// When a queued task whose account is held or paused past `limit_wait_minutes` was last tried for a handover and
    /// found no free agent; a task is tried again only after [`held_handover::HELD_HANDOVER_RETRY`]. Not persisted:
    /// after a restart the first pass tries again.
    held_handover_tries: BTreeMap<TaskId, Timestamp>,
    /// What stops the run of each task that has one going, by task.
    cancels: HashMap<TaskId, CancellationToken>,
    /// The tasks whose run the human has stopped, and how: the end of the run decides their status.
    halts: HashMap<TaskId, Halt>,
    /// Requested stop causes for current runs, removed when each run ends.
    stop_causes: HashMap<TaskId, StopCause>,
    /// Worker tasks whose run the human stopped with `agent stop`: their request is settled as stopped, not the task
    /// halt of an ordinary stop or pause. Removed when the run's join is settled.
    request_stops: HashSet<TaskId>,
    /// When each paused task is queued again.
    wakes: HashMap<TaskId, Timestamp>,
    /// The tasks the human paused with `agent pause`, with when, `None` when the clock could not be read: a task in it is
    /// paused for the human whatever its last run ended with (a refusal by its provider included), until a control moves it
    /// again. Read back from the controls in the history when the daemon starts.
    human_pauses: HashMap<TaskId, Option<Timestamp>>,
    /// How many hangs in a row each task has had without progress.
    hangs: HashMap<TaskId, u32>,
    /// How many notices each supervisor sent in the last hour, for the daemon's notify path.
    supervisor_notices: Box<SupervisorNotices>,
    /// Registry shared with room history and daemon logging.
    room_secrets: agent_runtime::control_tokens::RuntimeSecrets,
    /// OS-backed source of carrying credentials.
    room_token_factory: agent_runtime::control_tokens::TokenFactory,
    /// Successful outside-turn posts in the last hour; resets on restart.
    room_posts: HashMap<agent_core::ids::SupervisorName, Vec<Timestamp>>,
    /// For each author the last 64 request ids of its posts with the entry each first send wrote; an id
    /// on the list answers the read instead of writing again. In memory only: an id from before a restart is simply
    /// unknown, and a repeat then writes a copy once.
    room_seen: HashMap<RoomAuthor, VecDeque<(RoomRequestId, RoomId)>>,
    /// Tasks whose sleeping run was already told that its hosted bus did not start, for the current bus failure; cleared
    /// once a run of the task has a working bus again, so the human is told once per failure, not on every wake.
    bus_notices_told: HashSet<TaskId>,
    /// Why a queued task of a team starts now; read when its run is made ready.
    reasons: HashMap<TaskId, Why>,
    /// Tasks explicitly resumed by the human by task ID; consumed at their next start, including a reviewer without work.
    explicit_resumes: HashSet<TaskId>,
    /// The role each task's last run of this daemon was started with; a task without an entry has had no run since the
    /// daemon started, and its coordinator is given the role on its next reported resume.
    roles_started: HashMap<TaskId, Role>,
    /// What each task's next questions file held when its current run was planned, so a stale file is not mistaken for one
    /// the run wrote.
    questions_at_start: HashMap<TaskId, (std::num::NonZeroU32, unasked::AtStart)>,
    /// The member tasks whose work the state owes to their lead and whose message, with its briefing, waits in the outbox:
    /// not briefed again until the bus took it, when the state is told so. Empty after a restart, so that what is still
    /// owed is told again.
    leads_being_told: HashSet<TaskId>,
    /// The reference of the snapshot a restart took of the worktree of each task whose run it cut and started anew: the
    /// briefing of the task's new session names it instead of taking another. Empty after the first run of each.
    cut_snapshots: HashMap<TaskId, String>,
    /// The rounds closed as merged, each with its team, whose numbered snapshots are not removed yet: the daemon removes them
    /// at the head of its next turn, before the worktrees of the merged team go.
    merged_unpruned: Vec<(TeamId, RoundId)>,
    /// The newest message of the bus when each lead's run that goes on began: what the lead says to its member after it is
    /// the reason of what it returns in that run. Not kept over a restart: a run that was going is not finished by the
    /// daemon that starts. A task whose mark could not be read has none.
    lead_marks: HashMap<TaskId, std::num::NonZeroU64>,
    /// How often each task was woken for the newest message that waits for it.
    wake_counts: HashMap<TaskId, wakes::WakeCount>,
    /// What the log line of the run of a task that was woken says of the wake-up; read when the run starts.
    wake_notes: HashMap<TaskId, wakes::WakeNote>,
    /// Whether the last look at the bus log for the messages to the human could not read it, so that a fault that lasts
    /// is told once and not at every look.
    human_log_unreadable: bool,
    /// The solo tasks the harness put a message on the bus for and has not woken for it yet. A solo team is not on the
    /// bus, so the bus cannot wake its task; the next look of the team wakes such a task when it waits and the bus still
    /// has unread messages for it. Kept in memory only: a message sent before a restart of the daemon does not wake a
    /// solo task after it. A `BTreeSet`, so that the tasks are woken in the order of their ids.
    solo_messages: BTreeSet<TaskId>,
    /// What is still to be done on the bus, oldest first: it is tried again at every look until it is done.
    outbox: VecDeque<Outbound>,
    /// The shares whose state a run's end or a missing-file ask changed and that no look has saved yet: the next look of the team
    /// saves them.
    share_changes_unsaved: Vec<ShareId>,
    /// The requests for workers that are being served, by the task of the worker.
    serving: HashMap<TaskId, Served>,
    /// Startup reconciliation fences worker dispatch while its bus operations wait to be retried.
    request_recovery: owned_request::RequestRecovery,
    /// Pool bookkeeping is boxed to keep owner lifecycle futures compact.
    pool_dispatch: Box<PoolDispatch>,
    /// The teams that are finished and closed: the human was told.
    closed: HashSet<TeamId>,
    /// The reminders of Serena still to be put on the bus, and the runs whose reminder the bus took or refused on domain
    /// grounds, so that each reminder goes out once, a domain refusal is dropped, and a retryable failure is tried again.
    reminders: reminder::Backlog,
    /// When each task with a run going was last looked at for the reminder to commit, both for once-a-minute throttling
    /// and for callers observing completed looks on a running daemon.
    commit_looks: commit_reminder::CommitLookState,
    /// The checkpoints of the rounds: the steps waiting for their snapshot and what the last checkpoint of each task kept.
    checkpoints: Box<checkpoint::Checkpoints>,
    /// The head and the time of the reminder to commit that went to each task, until a look sees a new head — the end of a
    /// run does not drop it. Held in memory only: a restart of the daemon re-arms the reminder.
    commit_reminded: HashMap<TaskId, (agent_core::state::CommitId, Timestamp)>,
    /// The orders to commit of the runs the daemon cut for ignoring the reminder: kept from the cut until the run has
    /// ended, which moves the order into [`Owner::reasons`]. Not kept over a restart of the daemon: the run that is
    /// resumed after one is resumed as any interrupted run, without the order.
    commit_cuts: HashMap<TaskId, commit_reminder::CommitOrder>,
    /// The tasks whose run was cut for the reminder they have at their head: one cut per reminder. Left when the head
    /// moves or the run is reminded again.
    commit_cut: HashSet<TaskId>,
    /// The (team, tip) pairs whose same-tip fold has been logged in a decision row, so that each pair is logged once
    /// and not again until the tip moves. Held in memory only: a restart of the daemon re-arms the log.
    logged_tip_folds: HashSet<(TeamId, CommitId)>,
    /// The cuts of the runs whose round went on past `[limits] round_minutes`: kept from the cut until the run has ended,
    /// which hands the task over. Not kept over a restart of the daemon: the next look cuts the resumed run again.
    overdue_cuts: HashMap<TaskId, round_limit::OverdueCut>,
    /// The member tasks whose newest ended run reported DONE with a gate that passed at the worktree's tip, from the
    /// start of the run that follows until it ends: [`Owner::time_done_run`] fills the set in [`Owner::start`], so that
    /// `[limits] round_minutes` does not cut a run that begins while the member waits for its lead with its pull request
    /// in review. Not kept over a restart of the daemon: the run that resumes after one is timed again.
    done_exempt: HashSet<TaskId>,
    /// Member-wait notices already logged for each lead and item; rearmed when that lead's next run starts.
    waits_told: HashSet<(TaskId, agent_core::ids::ItemId)>,
    /// The last branch tip told to the coordinator for each member task's `MemberFinished` notice, so a repeat DONE at
    /// the same tip posts no new notice and wakes nobody. Held in memory only: after a restart one repeated notice may
    /// come again.
    member_finished_tips: HashMap<TaskId, CommitId>,
    /// The file of the machine's test lock (`TEST_LOCK_FILE`, read when the daemon starts); a test run started in a
    /// task's worktree holds its run from being cut.
    test_lock_file: PathBuf,
    /// What the session of each task that was reminded of its full context is told by, so that it is told once: a resumed
    /// session keeps its ID, a new one is told anew. Held in memory only: a restart of the daemon re-arms the reminder.
    context_told: HashMap<TaskId, context_reminder::Told>,
    /// The teams to look at at the next turn of the loop, in the order of their IDs.
    looks: BTreeSet<TeamId>,
    /// The watch on the questions files; `None` when the system would not make one: the answers then arrive only
    /// through `agent answer` and the dashboard.
    watcher: Option<Watcher>,
    /// The questions files the human saved, as the watch reports them.
    saved: Option<Saves>,
    /// The tasks whose directory is watched.
    watched: HashSet<TaskId>,
    /// For each task that waits for answers, the problems of the last save the human was told about, so that the same
    /// save is not told twice.
    incomplete: HashMap<TaskId, String>,
    /// The saved questions files whose answers were refused because the history could not be read, by task: the owner
    /// judges them again on its ticks until they are taken, or the task no longer waits for them.
    #[expect(clippy::box_collection, reason = "keep owner futures under the size limit")]
    refused_saves: Box<HashMap<TaskId, answers::RefusedSave>>,
    /// The (task, number) answers that were already sent to a run that still goes, on the bus: the same save is sent at
    /// most once while the run goes. Cleared when the task's watch is released or its next run is prepared; never
    /// persisted, so a restart of the daemon tells the answers again in the run that still goes. Boxed to keep the
    /// owner's run futures under the size clippy allows.
    sent_while_running: Box<answers::SentWhileRunning>,
    /// The holds on the watchdog of each task that has a run going: a gate that waits for its turn takes one.
    holds: HashMap<TaskId, WatchdogHold>,
    /// What stops the gates of each task that asked for one, whether its run is going or not; the human's stop or pause
    /// of the task cancels and removes it.
    gate_stops: HashMap<TaskId, CancellationToken>,
    /// Shared devices board for resource runs.
    resources: Arc<Board>,
    /// In-flight `agent resource run` jobs, aborted on shutdown.
    resource_runs: JoinSet<()>,
    /// Replies whose arrival proves the gate service has finished using task files.
    gate_answers: JoinSet<()>,
    /// The bus requests of the gate triages: a worker reads the log of a failed gate. Each answer is handled by
    /// `gate_triage_done`, which tells the member of the request.
    gate_triages: JoinSet<Result<agent_runtime::agentbus::RequestId, gate::triage::TriageRefusal>>,
    /// The member of each triage in `gate_triages`, by the id of its task.
    gate_triage_members: HashMap<tokio::task::Id, gate::triage::TriageMember>,
    /// The worker-request lookups of the runs' commit guards: the bus subprocess runs outside the owner loop, and
    /// the asks already coalesced onto each are in `worker_request_waiters`. Aborted on shutdown.
    worker_requests_lookups: JoinSet<(TaskId, Result<Reply, Failure>)>,
    /// The askers of the lookups above, by the task they ask for; a task in this map has one lookup at work, and
    /// asks for it are coalesced onto it.
    worker_request_waiters: HashMap<TaskId, Vec<oneshot::Sender<Result<Reply, Failure>>>>,
    /// The checklist requests this daemon made and the passes whose checklist was not asked; boxed to keep owner
    /// lifecycle futures compact. Empty after a restart: a request of an earlier daemon is found on the bus, but its
    /// report goes out bare.
    checklists: Box<rounds::checklist::State>,
    /// The agent stage checks this daemon asked pool workers for, and how their runs ended; empty after a restart, so a
    /// check without a record is asked again and an answer of an earlier daemon is ignored. Boxed to keep owner
    /// lifecycle futures compact.
    stage_agents: Box<rounds::stages_agent::State>,
    /// Listings and results keyed by the exact round commits, without blocking the owner loop. Boxed to keep owner
    /// lifecycle futures compact.
    census_checks: Box<census::Comparisons>,
    /// Gate and shift bookkeeping is boxed to keep lifecycle futures compact.
    shift_tracking: Box<shift::Tracking>,
    /// The queue of the gate service; `None` for an owner that runs without one, which refuses every gate.
    gate: Option<GateQueue>,
    /// The autopilot; `None` for an owner that runs without one: no pull request is opened.
    pulls: Option<Pulls>,
    /// The clients of GitHub, by repository.
    github: HashMap<agent_core::config::RepoName, agent_runtime::github::GitHub>,
    /// What the autopilot remembers between two looks.
    ///
    /// Boxed, as the pool and shift bookkeeping, to keep owner lifecycle futures compact.
    watch: Box<rounds::PullWatch>,
    /// The git results that depend only on commits, computed once per commit while the daemon runs; empty after a
    /// restart.
    git_memo: git_memo::GitMemo,
    /// The server's base commits read during the current pass of `team_life`; closed outside a pass.
    base_tips: base::PassBaseTips,
    /// Where what happens is recorded for good; off for an owner that runs without one.
    history: History,
    /// Cancelled when the daemon is to stop: the runs it starts stop with it.
    shutdown: CancellationToken,
    /// Whether free space was below low threshold on last check.
    was_low_space: bool,
    /// Disk work that runs off the loop: build directory removals and the low-space listing. Each outcome is handled
    /// by the loop when it is ready.
    disk_jobs: JoinSet<disk::DiskJob>,
    /// Build directories of tasks whose run was going when their round closed; removed when the run ends.
    deferred_targets: BTreeMap<TaskId, PathBuf>,
    /// The round whose close deferred the build directory in `deferred_targets` of each task: when the run ends, the
    /// directory is kept if another open round holds the task by then.
    deferred_rounds: BTreeMap<TaskId, RoundId>,
    /// The proposals of solo tasks to split an item that the human was told about, once for each task and item.
    solo_splits: solo_split::SoloSplitsTold,
    /// Build directory removals not yet ended; a task with one is not started.
    pending_removals: disk::PendingRemovals,
    /// The reclaim work of the low-space crossing the owner is in: its counts, its removals still out, and the
    /// low-space notice those removals hold back.
    reclaim: disk::Reclaim,
    /// Removal clients waiting for the final outcome of their disk job, including during shutdown.
    removal_waiters: HashMap<JoinId, oneshot::Sender<Result<Reply, Failure>>>,
    /// Whether free space was below min threshold on last check.
    was_min_space: bool,
    /// Cached plan summaries of tasks, refreshed when a run ends.
    task_plans: HashMap<TaskId, Vec<PlanStepSummary>>,
    /// The command checks of finished runs that run in the background, one batch per run.
    checks: JoinSet<plan::CheckBatch>,
    /// The longest stretch a step check may wait in line for the test lock before it is not judged; every check of the
    /// owner gets it as its `lock_wait_limit`. The constant in production; a test sets it short to reach that path.
    check_lock_wait_limit: Duration,
    /// The task whose run each batch of command checks judges, by the batch's task ID in the runtime.
    checking: HashMap<tokio::task::Id, TaskId>,
    /// Background command check batches aborted by `halt_parked_check`, ignored if they had already completed.
    aborted_checks: HashSet<tokio::task::Id>,
    /// The finished runs whose end waits for their command checks, by task: each is finished when its batch ends.
    parked: HashMap<TaskId, plan::Parked>,
    /// The checks of the requests of workers, which run in the background.
    request_checks: JoinSet<agent_runtime::worker_request::Found>,
    /// What each of them judges, by its task ID in the runtime.
    request_checking: HashMap<tokio::task::Id, worker_result::Checking>,
    /// The last background operation on the warm check build of each task, so that the next one of that task runs
    /// after it. A handle is dropped once it has finished.
    check_build_ops: HashMap<TaskId, tokio::task::JoinHandle<()>>,
    /// The files of requests of workers that were told as unreadable, so that each is told once.
    unreadable_requests: HashSet<String>,
    /// The requests of workers that were answered by this daemon, so that a file that could not be removed is not answered again.
    answered_requests: HashSet<agent_runtime::agentbus::RequestId>,
    /// The requests whose result was wrong and that wait in the bus's queue for a second try, with what their next worker
    /// and their requester are told.
    again: HashMap<agent_runtime::agentbus::RequestId, worker_result::Again>,
    /// Outstanding workspace cleanup obligations after dispatch failure when release failed.
    pub(in crate::daemon::owner) cleanup_obligations: Vec<teams::CleanupObligation>,
}

/// The next report of the watch on the questions files; never, when the files are not watched.
async fn next_report(saves: &mut Option<Saves>) -> Option<Report> {
    match saves {
        Some(saves) => saves.recv().await,
        None => std::future::pending().await,
    }
}

/// The new status and notice when a refusal was handled by a change of agent or a wait for a free one.
#[derive(Debug)]
pub(super) struct RefusalHandled {
    /// The new status of the task.
    pub(super) status: TaskStatus,
    /// The notice to send to the human.
    pub(super) notice: Notice,
}

/// The path of the test lock file from `TEST_LOCK_FILE`, or the default lock path.
fn default_test_lock_file() -> PathBuf {
    std::env::var_os("TEST_LOCK_FILE").map_or_else(|| PathBuf::from(test_lock::DEFAULT_LOCK_FILE), PathBuf::from)
}

impl Owner {
    /// The `[workers]` of the repository `team` works on: its rules file laid over the global configuration; the
    /// global configuration when the state no longer holds `team`, whose work is then over anyway.
    fn worker_settings_of(&self, team: &TeamId) -> WorkerSettings {
        self.repo_config_of(team).workers().clone()
    }

    /// The `[replacement]` of the repository `team` works on: its rules file laid over the global configuration;
    /// the global configuration when the state no longer holds `team`, whose work is then over anyway.
    fn replacement_settings_of(&self, team: &TeamId) -> Replacement {
        self.repo_config_of(team).replacement()
    }

    /// The `[replacement]` of the repository `task` works for: its team's rules file laid over the global
    /// configuration; an error when the state does not hold `task`.
    ///
    /// # Errors
    /// [`OwnerError::LostTask`] when the task is not in the state.
    fn replacement_of_task(&self, task: &TaskId) -> Result<Replacement, OwnerError> {
        self.parts
            .state
            .find_task(task)
            .map(|found| self.parts.settings.config_for(found.team.repo()).replacement())
            .ok_or_else(|| OwnerError::LostTask { task: task.clone() })
    }

    /// The `[plan]` and `[repo]`-carrying configuration of the repository `team` works on: its rules file laid over
    /// the global configuration; the global configuration when the state no longer holds `team`, whose work is then
    /// over anyway.
    fn repo_config_of(&self, team: &TeamId) -> &Config {
        self.parts.state.team(team).map_or(&self.parts.settings.config, |team| {
            self.parts.settings.config_for(team.repo())
        })
    }

    /// The refusal for a task that is not in the state: a pool worker's task, which only `self.serving` knows, is
    /// named as one, so that the human is sent to `agent status --running` instead of being told it does not exist.
    pub(super) fn no_such_task(&self, task: &TaskId) -> Failure {
        match self.serving.get(task) {
            Some(served) => not_found(format!(
                "{task} is a worker's task (request H{} of {}): see `agent status --running`",
                served.request.number(),
                served.requester
            )),
            None => not_found(format!("there is no task {task}")),
        }
    }

    /// The summary of `team` as `agent status` shows it: with the limit of returns `[replacement] rejections` sets.
    fn described(&self, team: &agent_core::state::Team) -> TeamSummary {
        let mut summary = TeamSummary::described(team).with_rejection_limit(
            self.parts
                .settings
                .config_for(team.repo())
                .replacement()
                .rejections()
                .get(),
        );
        let going = self.all_runs_going();
        mark_runs_elsewhere(&mut summary.members, &going, self.parts.settings.config.limits());
        summary
    }

    /// An owner made of `parts`.
    #[expect(
        clippy::too_many_lines,
        reason = "the constructor lists every field of the owner; check_lock_wait_limit is the one that makes it 101 lines"
    )]
    pub(super) fn new(mut parts: OwnerParts, shutdown: CancellationToken) -> Self {
        queue_legacy_team_replaces(&mut parts.state);
        let (watcher, saved) = question_watcher();
        let task_git = agent_runtime::git::task::TaskGit::from_settings(parts.store.home().clone(), &parts.settings);
        parts.engine.attach_task_git_if_unset(task_git.clone());
        Self {
            started_at: agent_core::ids::Clock::now(&parts.clock),
            bus_inputs: std::sync::Arc::new(super::bus_host::prepare(parts.store.home(), &parts.settings.config)),
            bus_host_failures: std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashSet::new())),
            task_git,
            idle_attempts: HashMap::new(),
            notice_retry_skips: 0,
            parts: Box::new(parts),
            runs: JoinSet::new(),
            running: HashMap::new(),
            request_runs: HashMap::new(),
            in_flight: HashSet::new(),
            agent_waits: HashSet::new(),
            switch_warnings: HashSet::new(),
            warned_investigation_deliveries: HashSet::new(),
            warned_team_replaces: BTreeSet::new(),
            account_waits: HashSet::new(),
            drain_until: None,
            drain_waits: HashSet::new(),
            held_handover_tries: BTreeMap::new(),
            cancels: HashMap::new(),
            halts: HashMap::new(),
            stop_causes: HashMap::new(),
            request_stops: HashSet::new(),
            wakes: HashMap::new(),
            human_pauses: HashMap::new(),
            hangs: HashMap::new(),
            supervisor_notices: Box::default(),
            room_posts: HashMap::new(),
            room_seen: HashMap::new(),
            room_secrets: agent_runtime::control_tokens::RuntimeSecrets::default(),
            room_token_factory: crate::control_tokens::generate,
            bus_notices_told: HashSet::new(),
            reasons: HashMap::new(),
            explicit_resumes: HashSet::new(),
            roles_started: HashMap::new(),
            questions_at_start: HashMap::new(),
            leads_being_told: HashSet::new(),
            cut_snapshots: HashMap::new(),
            merged_unpruned: Vec::new(),
            lead_marks: HashMap::new(),
            wake_counts: HashMap::new(),
            wake_notes: HashMap::new(),
            solo_messages: BTreeSet::new(),
            outbox: VecDeque::new(),
            share_changes_unsaved: Vec::new(),
            serving: HashMap::new(),
            request_recovery: owned_request::RequestRecovery::Ready,
            pool_dispatch: Box::default(),
            closed: HashSet::new(),
            reminders: reminder::Backlog::default(),
            commit_looks: commit_reminder::CommitLookState::default(),
            checkpoints: Box::default(),
            commit_reminded: HashMap::new(),
            commit_cuts: HashMap::new(),
            overdue_cuts: HashMap::new(),
            done_exempt: HashSet::new(),
            waits_told: HashSet::new(),
            member_finished_tips: HashMap::new(),
            commit_cut: HashSet::new(),
            logged_tip_folds: HashSet::new(),
            test_lock_file: default_test_lock_file(),
            context_told: HashMap::new(),
            looks: BTreeSet::new(),
            watcher,
            saved,
            watched: HashSet::new(),
            incomplete: HashMap::new(),
            refused_saves: Box::default(),
            sent_while_running: Box::default(),
            holds: HashMap::new(),
            gate_stops: HashMap::new(),
            resources: Arc::new(Board::default()),
            resource_runs: JoinSet::new(),
            worker_requests_lookups: JoinSet::new(),
            worker_request_waiters: HashMap::new(),
            gate_answers: JoinSet::new(),
            gate_triages: JoinSet::new(),
            gate_triage_members: HashMap::new(),
            checklists: Box::default(),
            stage_agents: Box::default(),
            census_checks: Box::new(census::Comparisons::default()),
            shift_tracking: Box::default(),
            gate: None,
            pulls: None,
            github: HashMap::new(),
            watch: Box::default(),
            git_memo: git_memo::GitMemo::default(),
            base_tips: base::PassBaseTips::default(),
            history: History::disabled(),
            shutdown,
            was_low_space: false,
            disk_jobs: JoinSet::new(),
            deferred_targets: BTreeMap::new(),
            deferred_rounds: BTreeMap::new(),
            solo_splits: solo_split::SoloSplitsTold::default(),
            pending_removals: disk::PendingRemovals::default(),
            reclaim: disk::Reclaim::default(),
            removal_waiters: HashMap::new(),
            was_min_space: false,
            task_plans: HashMap::new(),
            checks: JoinSet::new(),
            check_lock_wait_limit: agent_runtime::plan::check::CHECK_LOCK_WAIT_LIMIT,
            checking: HashMap::new(),
            request_checks: JoinSet::new(),
            request_checking: HashMap::new(),
            check_build_ops: HashMap::new(),
            unreadable_requests: HashSet::new(),
            human_log_unreadable: false,
            answered_requests: HashSet::new(),
            again: HashMap::new(),
            aborted_checks: HashSet::new(),
            parked: HashMap::new(),
            cleanup_obligations: Vec::new(),
        }
    }

    /// The same, recording what happens in `history`.
    pub(super) fn with_history(mut self, history: History) -> Self {
        self.history = history;
        self
    }

    /// The same, with the gates it is asked for going to `queue`.
    pub(super) fn with_gate(mut self, queue: GateQueue) -> Self {
        self.gate = Some(queue);
        self
    }

    /// The same, with the shared devices of the daemon, whose locks the resource runs take.
    pub(super) fn with_resources(mut self, board: Arc<Board>) -> Self {
        self.resources = board;
        self
    }

    /// The same, sharing `task_git` across the owner, run engine and gate service.
    pub(super) fn with_task_git(mut self, task_git: agent_runtime::git::task::TaskGit) -> Self {
        self.parts.engine = self.parts.engine.clone().with_task_git(task_git.clone());
        self.task_git = task_git;
        self
    }

    /// Returns a bound Git handle for `worktree` attributed to `task` with `agent`'s commit identity.
    pub(super) fn task_git_for(
        &self,
        task: &TaskId,
        worktree: &AbsolutePath,
        agent: &AgentName,
    ) -> agent_runtime::git::Git {
        self.task_git.git(
            task,
            worktree,
            agent_runtime::git::CommitIdentity::for_agent(self.parts.settings.config.git(), agent),
        )
    }

    /// Returns a bound Git handle for `worktree` attributed to `task` with an explicit commit `identity`.
    pub(super) fn task_git_with_identity(
        &self,
        task: &TaskId,
        worktree: &AbsolutePath,
        identity: agent_runtime::git::CommitIdentity,
    ) -> agent_runtime::git::Git {
        self.task_git.git(task, worktree, identity)
    }

    /// Returns a bound Git handle when `dir` is a task worktree under this home, or an unbound handle for a repository
    /// checkout outside the worktrees tree.
    pub(super) fn git_for_checkout(
        &self,
        dir: &AbsolutePath,
        identity: agent_runtime::git::CommitIdentity,
    ) -> agent_runtime::git::Git {
        match self.parts.store.home().worktree_of(dir.as_path()) {
            Some((_repo, task)) => self.task_git.git(&task, dir, identity),
            None => self.task_git.checkout(dir.clone(), identity),
        }
    }

    /// The same, with the pull requests it is asked for opened and reviewed as `pulls` says.
    pub(super) fn with_pulls(mut self, pulls: Pulls) -> Self {
        self.pulls = Some(pulls);
        self
    }

    /// The same, publishing completed commit-reminder worktree look times into `looks`.
    pub(super) fn with_commit_looks(mut self, looks: CommitLooks) -> Self {
        self.commit_looks.set_shared(looks);
        self
    }

    /// Gives the owner the pull requests it is asked for, keeping those it has.
    #[cfg(test)]
    pub(super) fn set_pulls(&mut self, pulls: Pulls) {
        self.pulls = Some(pulls);
    }

    /// Serves `inbox` and runs the tasks until the shutdown is cancelled; then stops the runs and records them.
    ///
    /// # Errors
    /// [`OwnerError`] when the state cannot be saved or is found inconsistent.
    #[expect(
        clippy::too_many_lines,
        reason = "one arm per kind of owner step; each arm carries its own start and end time for owner_busy"
    )]
    pub(super) async fn run(mut self, mut inbox: mpsc::Receiver<Message>) -> Result<(), OwnerError> {
        self.parts.store.migrate_records().await?;
        let now = Timestamp::now(&self.parts.clock)?;
        if let Some(from) = self.parts.store.home().read_alive().await
            && from < now
        {
            self.parts.state.record_outage(Outage { from, to: now });
            self.save().await?;
            tracing::info!(
                event = LogEvent::DaemonOutageRecorded.as_str(),
                from = %from,
                to = %now,
                minutes = (now.as_utc() - from.as_utc()).whole_minutes(),
                "daemon outage recorded"
            );
        }
        let mut alive_at = None;
        self.write_heartbeat(now, &mut alive_at).await;
        self.recover().await?;
        self.expire_room_turn(Timestamp::now(&self.parts.clock)?).await?;
        self.migrate_baseline_questions().await?;
        self.adopt_open_questions().await?;
        let mut retained_at = None;
        let mut idle_checked_at: Option<Timestamp> = None;
        let mut tick = tokio::time::interval(self.parts.tick.max(Duration::from_millis(1)));
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            let now = Timestamp::now(&self.parts.clock)?;
            if let Some(request) = super::history::retention_due(
                &self.parts.settings.config,
                self.parts.store.home(),
                now,
                &mut retained_at,
            ) {
                self.history.retain(request);
                if let Some(before) = super::history::calls_cutoff(&self.parts.settings.config, now) {
                    self.history.retain_calls(before);
                }
            }
            if idle_checked_at.is_none_or(|last| (now.as_utc() - last.as_utc()).whole_seconds() >= IDLE_SCAN_SECONDS) {
                self.check_idle_teams().await?;
                idle_checked_at = Some(now);
            }
            self.flush_checkpoints().await;
            self.prune_merged_rounds().await;
            self.team_life().await?;
            self.drain_git_refusals().await?;
            self.start_queued().await?;
            let pass_ended = Timestamp::now(&self.parts.clock)?;
            self.note_busy(OwnerStep::Pass, now, pass_ended);
            tokio::select! {
                () = self.shutdown.cancelled() => break,
                () = self.task_git.notified() => {
                    let started = Timestamp::now(&self.parts.clock)?;
                    self.drain_git_refusals().await?;
                    let ended = Timestamp::now(&self.parts.clock)?;
                    self.note_busy(OwnerStep::GitRefusals, started, ended);
                }
                message = inbox.recv() => match message {
                    Some(message) => {
                        let started = Timestamp::now(&self.parts.clock)?;
                        let step = OwnerStep::of(&message);
                        self.handle(message).await?;
                        let ended = Timestamp::now(&self.parts.clock)?;
                        self.note_busy(step, started, ended);
                    }
                    None => break,
                },
                Some(joined) = self.resource_runs.join_next() => {
                    if let Err(error) = joined {
                        tracing::error!(%error, "resource run task panicked");
                    }
                }
                Some(joined) = self.worker_requests_lookups.join_next_with_id() => {
                    let started = Timestamp::now(&self.parts.clock)?;
                    self.worker_request_lookup_done(joined);
                    let ended = Timestamp::now(&self.parts.clock)?;
                    self.note_busy(OwnerStep::WorkerRequests, started, ended);
                }
                Some(joined) = self.gate_answers.join_next_with_id() => {
                    let started = Timestamp::now(&self.parts.clock)?;
                    self.gate_answer_done(joined)?;
                    let ended = Timestamp::now(&self.parts.clock)?;
                    self.note_busy(OwnerStep::GateAnswer, started, ended);
                }
                Some(joined) = self.shift_tracking.start_checks.answers.join_next_with_id() => {
                    let started = Timestamp::now(&self.parts.clock)?;
                    self.start_check_done(joined).await?;
                    let ended = Timestamp::now(&self.parts.clock)?;
                    self.note_busy(OwnerStep::StageAnswer, started, ended);
                }
                Some(joined) = self.watch.follow_up_answers.join_next_with_id() => {
                    let started = Timestamp::now(&self.parts.clock)?;
                    self.follow_up_answer_done(joined).await?;
                    let ended = Timestamp::now(&self.parts.clock)?;
                    self.note_busy(OwnerStep::StageAnswer, started, ended);
                }
                Some(joined) = self.watch.produced_list_starts.answers.join_next_with_id() => {
                    let started = Timestamp::now(&self.parts.clock)?;
                    Box::pin(self.produced_list_answer_done(joined)).await?;
                    let ended = Timestamp::now(&self.parts.clock)?;
                    self.note_busy(OwnerStep::StageAnswer, started, ended);
                }
                Some(joined) = self.watch.stage_answers.join_next_with_id() => {
                    let started = Timestamp::now(&self.parts.clock)?;
                    self.stage_answer_done(joined).await?;
                    let ended = Timestamp::now(&self.parts.clock)?;
                    self.note_busy(OwnerStep::StageAnswer, started, ended);
                }
                Some(joined) = self.gate_triages.join_next_with_id() => {
                    let started = Timestamp::now(&self.parts.clock)?;
                    self.gate_triage_done(joined)?;
                    let ended = Timestamp::now(&self.parts.clock)?;
                    self.note_busy(OwnerStep::GateAnswer, started, ended);
                }
                Some(joined) = self.census_checks.next() => {
                    let started = Timestamp::now(&self.parts.clock)?;
                    self.census_checks.complete(joined)?;
                    self.look_at_every_team();
                    let ended = Timestamp::now(&self.parts.clock)?;
                    self.note_busy(OwnerStep::Census, started, ended);
                },
                Some(joined) = self.runs.join_next_with_id() => {
                    let started = Timestamp::now(&self.parts.clock)?;
                    self.settle_joined(joined).await?;
                    let ended = Timestamp::now(&self.parts.clock)?;
                    self.note_busy(OwnerStep::RunEnd, started, ended);
                }
                Some(report) = next_report(&mut self.saved) => {
                    let started = Timestamp::now(&self.parts.clock)?;
                    self.reported(report).await?;
                    let ended = Timestamp::now(&self.parts.clock)?;
                    self.note_busy(OwnerStep::Report, started, ended);
                }
                Some(joined) = self.disk_jobs.join_next_with_id() => {
                    let started = Timestamp::now(&self.parts.clock)?;
                    self.disk_job_done(joined).await;
                    let ended = Timestamp::now(&self.parts.clock)?;
                    self.note_busy(OwnerStep::DiskJob, started, ended);
                }
                Some(joined) = self.checks.join_next_with_id() => {
                    let started = Timestamp::now(&self.parts.clock)?;
                    self.check_batch_done(joined).await?;
                    let ended = Timestamp::now(&self.parts.clock)?;
                    self.note_busy(OwnerStep::CheckBatch, started, ended);
                }
                Some(joined) = self.request_checks.join_next_with_id() => {
                    let started = Timestamp::now(&self.parts.clock)?;
                    self.request_check_done(joined).await?;
                    let ended = Timestamp::now(&self.parts.clock)?;
                    self.note_busy(OwnerStep::RequestCheck, started, ended);
                }
                _ = tick.tick() => {
                    self.on_tick(&mut alive_at).await?;
                }
            }
        }
        // A run still waiting for its start checks is lost with the daemon: its client is not answered as started.
        self.shift_tracking.start_checks.pending.clear();
        self.shift_tracking.start_checks.retrying.clear();
        self.shift_tracking.start_checks.answers.abort_all();
        // A follow-up start still waiting for its answer is left for recovery after the next start.
        self.watch.follow_up_pending.clear();
        self.watch.follow_up_answers.abort_all();
        // An after-merge follow-up start still waiting for its answer is started again by the recovery after the restart.
        self.watch.after_merge_follow_ups_pending.clear();
        self.watch.produced_list_starts.pending.clear();
        self.watch.produced_list_starts.answers.abort_all();
        let census_stopped = self.census_checks.stop().await;
        let checks_stopped = self.stop_checks().await;
        let stopped = self.stop_runs().await;
        // What the runs' ends told the bus is carried out before the daemon ends: a lead given a member's work at the end
        // of the last retry is told even when the daemon stops then, as the state already says the member stopped.
        self.brief_leads().await;
        self.queue_busy_handover_notices().await?;
        if let Err(error) = self.flush_outbox().await {
            tracing::warn!(
                event = LogEvent::BusDown.as_str(),
                error = %error_chain(&error),
                "the bus could not be told what the last runs left before the daemon ends"
            );
        }
        // The removals and listings already started finish before the owner ends: a stopped daemon leaves no build
        // directory half removed.
        while let Some(joined) = self.disk_jobs.join_next_with_id().await {
            self.disk_job_done(joined).await;
        }
        self.resource_runs.abort_all();
        while let Some(joined) = self.resource_runs.join_next().await {
            if let Err(error) = joined
                && !error.is_cancelled()
            {
                tracing::error!(%error, "resource run task panicked");
            }
        }
        while let Some(joined) = self.gate_answers.join_next_with_id().await {
            self.gate_answer_done(joined)?;
        }
        while let Some(joined) = self.watch.stage_answers.join_next_with_id().await {
            self.stage_answer_done(joined).await?;
        }
        while let Some(joined) = self.gate_triages.join_next_with_id().await {
            self.gate_triage_done(joined)?;
        }
        self.worker_requests_lookups.abort_all();
        while let Some(joined) = self.worker_requests_lookups.join_next().await {
            if let Err(joined) = joined
                && !joined.is_cancelled()
            {
                tracing::error!(%joined, "the worker requests lookup panicked");
            }
        }
        self.shutdown_worker_requests();
        census_stopped?;
        checks_stopped?;
        stopped
    }

    // ---- start and recovery ---------------------------------------------------------------------------------

    /// Forgets the provider refusals of names that are neither an agent nor an investigator of the configuration: a name
    /// renamed or removed in `agents.toml` would otherwise stay on `agent status` as refused until its return time.
    async fn forget_unknown_refusals(&mut self) -> Result<(), OwnerError> {
        let config = &self.parts.settings.config;
        let forgotten = self.parts.state.forget_refusals_except(|name| {
            config.agent(name).is_some()
                || config
                    .investigators()
                    .keys()
                    .any(|known| known.as_str() == name.as_str())
        });
        if forgotten.is_empty() {
            return Ok(());
        }
        tracing::warn!(
            event = LogEvent::RestartCorrected.as_str(),
            agents = ?forgotten,
            "provider refusals of names the configuration no longer has were forgotten"
        );
        self.save().await
    }

    /// A heartbeat failure does not stop work: keep the previous success so the next tick retries it.
    async fn write_heartbeat(&self, now: Timestamp, alive_at: &mut Option<Timestamp>) {
        match self.parts.store.home().write_alive(now).await {
            Ok(()) => *alive_at = Some(now),
            Err(error) => tracing::warn!(
                path = %self.parts.store.home().daemon_alive_file().display(),
                error = %error_chain(&error),
                "cannot write daemon heartbeat; retrying on the next tick"
            ),
        }
    }

    /// Handles tasks whose session retries were exhausted during startup recovery.
    async fn recover_exhausted(&mut self, exhausted: &[TaskId], now: Timestamp) -> Result<(), OwnerError> {
        for task in exhausted {
            let located = self.locate(task)?;
            // The retries of the session are used up: the ladder may still start the task in a new session, or another
            // agent or the lead take it over.
            let next = match self.restart_anew(task, &located)? {
                Step::NewSession | Step::HandedOver => Some(TaskStatus::Queued),
                Step::ToLead => Some(TaskStatus::Stopped),
                Step::Waits => Some(TaskStatus::Paused),
                Step::SameSession | Step::Failed => None,
            };
            if let Some(status) = next {
                let mut events = Vec::new();
                let cause = (status == TaskStatus::Stopped).then_some(agent_core::state::IdleCause::WorkToLead);
                self.move_maybe_idle(task, &located.team, status, cause, &mut events)?;
                self.commit(task, &located, now, events, None).await?;
                if status == TaskStatus::Stopped {
                    self.after_run(task, &located, &RunEnd::NoStatus { exit_code: None }, None)?;
                }
                continue;
            }
            self.commit(task, &located, now, Vec::new(), Some(Notice::NoStatus { exit: None }))
                .await?;
            self.after_run(task, &located, &RunEnd::NoStatus { exit_code: None }, None)?;
        }
        Ok(())
    }

    /// Ends the runs a restart left going and finds the pauses to wake.
    async fn recover(&mut self) -> Result<(), OwnerError> {
        self.sweep_verify_checkouts().await;
        // A command check a dead daemon left running is ended before any run is looked at: nothing runs without its daemon.
        self.recover_leftover_checks().await?;
        let now = Timestamp::now(&self.parts.clock)?;
        let recovery = recover_with_config(&mut self.parts.state, now, &self.parts.settings.config)?;
        for task in &recovery.renewed {
            log_decision("restart", &task.as_str(), &"NewSession");
        }
        for (at, task) in recovery.wakes {
            self.wakes.insert(task, at);
        }
        self.wake_held_tasks(now);
        if self.update_holds(now).await {
            self.save().await?;
        }
        self.hangs.extend(recovery.hangs);
        self.record_recovered_ends(&recovery.interrupted);
        self.snapshot_interrupted(&recovery.interrupted, now).await;
        self.prune_at_start().await;
        self.checkpoint_daemon_started().await;
        self.load_plan_snapshots().await;
        self.load_human_pauses().await;
        self.recover_exhausted(&recovery.exhausted, now).await?;
        self.forget_unknown_refusals().await?;
        let repaired = super::recovery::reconcile_findings(&mut self.parts.state);
        for repair in &repaired {
            tracing::warn!(
                event = LogEvent::RestartCorrected.as_str(),
                team = %repair.team,
                pr = %repair.pr,
                items = ?repair.items,
                finding = %repair.finding.number,
                explanation = ?repair.finding.explanation,
                status = ?repair.finding.status,
                "the items of a pull request disagreed on a finding: the most advanced record now holds for all"
            );
        }
        if !repaired.is_empty() {
            self.parts.state.record_activities(Timestamp::now(&self.parts.clock)?);
            self.save().await?;
        }
        self.ask_unanswered_reviews().await?;
        self.recover_security_checks().await?;
        Box::pin(self.recover_follow_ups()).await?;
        self.recover_acceptance().await?;
        self.recover_stage_questions().await?;
        Box::pin(self.recover_acceptance_questions()).await?;
        Box::pin(self.recover_after_merge_questions()).await?;
        Box::pin(self.recover_produced_list_questions()).await?;
        self.recover_after_pr_merged_stages().await?;
        Box::pin(self.recover_stage_observations()).await?;
        self.hold_restarted_opinions().await?;
        self.remember_closed_teams();
        self.look_at_every_team();
        self.offer_reminders_left_by_a_restart().await;
        if !recovery.interrupted.is_empty() {
            tracing::warn!(
                event = LogEvent::RestartCorrected.as_str(),
                tasks = recovery.interrupted.len(),
                "runs that a restart interrupted have been reconciled"
            );
            self.parts.state.record_activities(Timestamp::now(&self.parts.clock)?);
            self.save().await?;
        }
        self.request_recovery = owned_request::RequestRecovery::Pending;
        self.retry_owned_recovery().await?;
        self.recover_plan_checks().await?;
        self.try_pending_team_replaces().await?;
        let open_teams: Vec<_> = self
            .parts
            .state
            .teams()
            .iter()
            .filter(|team| !super::team::is_finished(team))
            .map(|team| team.id().clone())
            .collect();
        for team in open_teams {
            if let Err(error) = self.trade_bus_records(&team).await {
                tracing::warn!(event = LogEvent::BusDown.as_str(), team = %team,
                    operation = "team_trade", error = %error_chain(&error),
                    "cannot reconcile bus task bindings at startup");
            }
        }
        Ok(())
    }

    /// Whether `item` is blocked from starting by the refused-agent filter (fresh assignment or task with no runs yet).
    pub(super) fn refused_for_start(&self, item: &Queued, refused: &[AgentName]) -> bool {
        refused.contains(&item.agent)
            && (matches!(self.reasons.get(&item.task), Some(Why::Assigned(_)))
                || self
                    .parts
                    .state
                    .find_task(&item.task)
                    .is_some_and(|task| task.member.runs().is_empty()))
    }

    /// The queued `waiting` that may start at `now`: those whose account is not paused or held and that are not a fresh
    /// assignment to an agent its provider refused. The others wait in the queue, not failed.
    fn startable(&self, waiting: Vec<Queued>, now: Timestamp) -> Vec<Queued> {
        let refused = self.parts.state.refused_agents_at(now);
        let held = self.held_account_names(now);
        waiting
            .into_iter()
            // No run of an account starts while its pause or its hold lasts; the tasks wait in the queue, not failed.
            .filter(|item| !self.account_is_paused(item.agent.as_str(), now))
            .filter(|item| !self.agent_is_held(item.agent.as_str(), &held))
            .filter(|item| !self.refused_for_start(item, &refused))
            .collect()
    }

    /// Whether `team` is held until its failed `before_task_starts` checks pass: its queued tasks wait for that, and
    /// no account hand-over may move them to another agent either.
    fn start_held(&self, team: &TeamId) -> bool {
        self.parts
            .state
            .team(team)
            .is_some_and(|team| team.start_hold().is_some())
    }

    /// Starts a run for every queued task that has none, as far as the limit allows.
    async fn start_queued(&mut self) -> Result<(), OwnerError> {
        // A stopping daemon starts nothing: its stop ends every run at once, and the loop may settle one of them before
        // it sees the stop; a queued task would take the agent that run freed, only to be cut a moment later.
        if self.shutdown.is_cancelled() {
            return Ok(());
        }
        self.retry_held_starts().await?;
        self.try_pending_team_replaces().await?;
        self.try_pending_investigation_deliveries().await?;
        // A removal that has ended but is not reaped yet would hold its task back while the tasks queued after it start:
        // the loop reaps in a random order against its other events. A removal still running stays in the way.
        while let Some(joined) = self.disk_jobs.try_join_next_with_id() {
            // Boxed: the future of this loop would otherwise grow every future that awaits `start_queued`.
            Box::pin(self.disk_job_done(joined)).await;
        }
        let waiting: Vec<Queued> = self
            .parts
            .state
            .queued_tasks()
            .into_iter()
            .filter(|item| {
                !(self.in_flight.contains(&item.task)
                    || self.pending_removals.contains(&item.task)
                    || self
                        .parts
                        .state
                        .pending_team_replaces()
                        .iter()
                        .any(|pending| pending.team == item.team && pending.to == item.agent)
                    || self.request_recovery == owned_request::RequestRecovery::Pending
                        && item.tier == agent_core::kinds::Tier::Worker)
            })
            // A held team's tasks wait for its checks; the account hand-over below must not move them either.
            .filter(|item| !self.start_held(&item.team))
            .collect();
        // A task that is no longer queued is no longer waiting for its agent.
        self.agent_waits
            .retain(|task| waiting.iter().any(|item| item.task == *task));
        self.account_waits
            .retain(|task| waiting.iter().any(|item| item.task == *task));
        self.drain_waits
            .retain(|task| waiting.iter().any(|item| item.task == *task));
        self.held_handover_tries
            .retain(|task, _| waiting.iter().any(|item| item.task == *task));
        // Fresh assignments must wait even when a reused task has earlier runs. Incumbent retries
        // remain governed by their pause and explicit human resume.
        let now = Timestamp::now(&self.parts.clock)?;
        let account_blocked = self.account_blocked_waiting(&waiting, now);
        let mut queued = self.startable(waiting, now);
        queued.extend(self.hand_over_held_tasks(account_blocked, now).await?);
        if queued.is_empty() {
            return Ok(());
        }
        if !self.space_allows_run().await {
            return Ok(());
        }
        // The runs that go, and each run this pass starts: a task judged later sees the slots the earlier ones took, and
        // a task that waits takes none.
        let mut going = self.all_runs_going();
        for item in queued {
            // Each launch is measured on its own: the space may have fallen since the last one started.
            if !self.launch_allowed().await {
                break;
            }
            // A measurement below the low limit may have started the removal of this task's build directory; the task
            // waits for that removal rather than starting on a directory being deleted.
            if self.pending_removals.contains(&item.task) {
                continue;
            }
            Box::pin(self.start_if_room(item, &mut going)).await?;
        }
        Ok(())
    }

    /// Starts the run of the queued `item` when its agent and its account have room for it, and counts it in `going`;
    /// otherwise the task stays queued and the wait is noted. A task handed over to a free agent while it waited is
    /// judged with the agent it has then.
    async fn start_if_room(&mut self, item: Queued, going: &mut Vec<Going>) -> Result<(), OwnerError> {
        let task = item.task;
        // While a restart waits, no new run starts: the task stays queued and starts at the first look after the lease
        // ends.
        let now = Timestamp::now(&self.parts.clock)?;
        if self.draining(now) {
            self.note_drain_wait(&task)?;
            return Ok(());
        }
        // An agent has its limit of runs over all teams: a task whose agent holds it waits, queued, for that run.
        let limit = limit_for(self.parts.settings.config.limits(), item.tier);
        if let Some(holder) = busy_run(&item.agent, limit, going).cloned() {
            // Waited for long enough, the task goes to a free agent of `[replacement] agents` and starts with it.
            if !self.hand_over_busy_wait(&task).await? {
                self.note_agent_wait(&task, &holder)?;
                return Ok(());
            }
        }
        if !self.try_pending_team_replace_for(&task).await? {
            return Ok(());
        }
        // The agent the task has now: a hand-over has given it another one than the queue listed.
        let agent = self
            .parts
            .state
            .find_task(&task)
            .ok_or_else(|| OwnerError::LostTask { task: task.clone() })?
            .member
            .agent()
            .agent_name();
        // An account has its limit of runs over all its agents: a task whose account holds it waits, queued.
        if let AccountSlot::Full(full) = slot_of(&self.parts.settings.config, &agent, going) {
            self.note_account_wait(&task, &full);
            return Ok(());
        }
        going.push(Going {
            agent,
            team: item.team,
            task: task.clone(),
        });
        self.agent_waits.remove(&task);
        self.account_waits.remove(&task);
        self.drain_waits.remove(&task);
        Box::pin(self.start(task)).await
    }

    /// Keeps the run's team identity while its requester may be removed.
    fn record_pool_run(&mut self, task: TaskId, served: Served, team: TeamId) {
        self.pool_dispatch.run_teams.insert(task.clone(), team);
        self.serving.insert(task, served);
    }

    /// Retries persisted replacements before planning any new runs.
    async fn try_pending_team_replaces(&mut self) -> Result<(), OwnerError> {
        let pending = self.parts.state.pending_team_replaces().iter().cloned().collect();
        self.try_team_replaces(pending).await
    }

    /// Completes a fresh busy hand-over before its replacement run starts.
    async fn try_pending_team_replace_for(&mut self, task: &TaskId) -> Result<bool, OwnerError> {
        let Some(found) = self.parts.state.find_task(task) else {
            return Ok(true);
        };
        let team = found.team.id().clone();
        let agent = found.member.agent().agent_name();
        let pending = self
            .parts
            .state
            .pending_team_replaces()
            .iter()
            .filter(|pending| pending.team == team && pending.to == agent)
            .cloned()
            .collect();
        self.try_team_replaces(pending).await?;
        Ok(!self
            .parts
            .state
            .pending_team_replaces()
            .iter()
            .any(|pending| pending.team == team && pending.to == agent))
    }

    /// Persists intent before calling the bus and completion before permitting a run.
    async fn try_team_replaces(
        &mut self,
        pending: Vec<agent_core::state::PendingTeamReplace>,
    ) -> Result<(), OwnerError> {
        if pending.is_empty() {
            return Ok(());
        }
        self.save().await?;
        for pending_replace in &pending {
            let team = &pending_replace.team;
            let from = &pending_replace.from;
            let to = &pending_replace.to;
            if self
                .parts
                .state
                .team(team)
                .is_some_and(|team| bus_records::is_trade(team, from, to))
            {
                self.parts.state.remove_pending_team_replace(team, from, to);
                self.warned_team_replaces.remove(pending_replace);
                continue;
            }
            match self.replace_team_member(team, from, to).await {
                Ok(()) => {
                    self.parts.state.remove_pending_team_replace(team, from, to);
                    self.warned_team_replaces.remove(pending_replace);
                }
                Err(error) => {
                    if !self.warned_team_replaces.insert(pending_replace.clone()) {
                        continue;
                    }
                    tracing::warn!(
                        event = LogEvent::BusDown.as_str(),
                        team = %team,
                        from = from.as_str(),
                        to = to.as_str(),
                        operation = "team_replace",
                        error = %error_chain(&error),
                        "the bus could not be told of a team member replacement"
                    );
                }
            }
        }
        self.save().await
    }

    /// Exit 3 settles only when an open team contains the replacement and no longer contains the old member.
    async fn replace_team_member(
        &self,
        team: &agent_core::ids::TeamId,
        from: &agent_core::ids::AgentName,
        to: &agent_core::ids::AgentName,
    ) -> Result<(), AgentBusError> {
        match self.parts.bus.team_replace(team, from, to).await {
            Err(
                error @ AgentBusError::Failed {
                    class: agent_runtime::agentbus::FailureClass::NotFound,
                    ..
                },
            ) => {
                let roster = self.parts.bus.team_get(team).await?;
                if !roster.done && !roster.members.contains_key(from) && roster.members.contains_key(to) {
                    Ok(())
                } else {
                    Err(error)
                }
            }
            result => result,
        }
    }

    /// Active team and request-owned runs, with legacy team workers counted once.
    fn all_runs_going(&self) -> Vec<Going> {
        let mut going = runs_going(self.parts.state.teams());
        going.extend(
            self.serving
                .iter()
                .filter(|(task, _)| self.parts.state.find_task(task).is_none())
                .filter_map(|(task, served)| {
                    self.pool_dispatch
                        .run_teams
                        .get(task)
                        .cloned()
                        .or_else(|| {
                            self.parts
                                .state
                                .find_task(&served.requester_task)
                                .map(|found| found.team.id().clone())
                        })
                        .map(|team| Going {
                            agent: served.worker.clone(),
                            team,
                            task: task.clone(),
                        })
                }),
        );
        going
    }

    /// The run that holds `agent` at its limit of runs over all teams, `None` when `agent` may run another task now.
    pub(super) fn run_holding(&self, agent: &Participant) -> Option<Going> {
        let limit = limit_for(self.parts.settings.config.limits(), agent.tier());
        let going = self.all_runs_going();
        busy_run(&agent.agent_name(), limit, &going).cloned()
    }

    /// Notes that the queued `task` waits for the run `holder`; the log says so once, not at every look of the loop.
    fn note_agent_wait(&mut self, task: &TaskId, holder: &Going) -> Result<(), OwnerError> {
        if self.agent_waits.insert(task.clone()) {
            let located = self.locate(task)?;
            // The team and the task are fields of the event itself: the history keeps them with the record.
            tracing::info!(
                event = LogEvent::TaskWaitsForAgent.as_str(),
                team = %located.team,
                task = %task,
                holder_team = %holder.team,
                holder_task = %holder.task,
                agent = %holder.agent,
                "the task waits: its agent runs another task at its limit of runs"
            );
        }
        Ok(())
    }

    /// Notes that the queued `task` waits for a restart of the daemon; the log says so once, not at every look of the
    /// loop.
    fn note_drain_wait(&mut self, task: &TaskId) -> Result<(), OwnerError> {
        if self.drain_waits.insert(task.clone()) {
            let located = self.locate(task)?;
            tracing::info!(
                event = LogEvent::DecisionTaken.as_str(),
                decision = "drain_for_restart",
                team = %located.team,
                task = %task,
                result = "wait",
                "the task waits: it waits for a restart of the daemon"
            );
        }
        Ok(())
    }

    /// Whether a restart drain holds new runs at `now`: the lease is still in force.
    fn draining(&self, now: Timestamp) -> bool {
        self.drain_until.is_some_and(|until| now < until)
    }

    /// Notes that the queued `task` waits because its account has its most runs going; the log says so once, not at every
    /// look of the loop.
    fn note_account_wait(&mut self, task: &TaskId, full: &AccountFull) {
        if self.account_waits.insert(task.clone()) {
            tracing::debug!(
                event = LogEvent::DecisionTaken.as_str(),
                decision = "account_slot",
                account = %full.account,
                task = %task,
                running = full.running,
                max_runs = full.limit.get(),
                result = "wait",
                "the task waits: its account has its most runs going"
            );
        }
    }

    /// Whether the shared process ceiling and disk reserve permit another launch.
    async fn launch_allowed(&mut self) -> bool {
        self.runs.len() < MAX_RUNS.get() && self.space_allows_run().await
    }

    /// Whether a new run may start now: the free space is measured and is at least `disk.min_free_gb`. A refusal
    /// notifies the human once while the space stays below the minimum.
    async fn space_allows_run(&mut self) -> bool {
        let Some(free_bytes) = self.check_free_space() else {
            return false;
        };
        let min_limit_gb = self.parts.settings.config.disk().min_free_gb;
        if free_bytes >= min_limit_gb.saturating_mul(GIBIBYTE) {
            return true;
        }
        if !self.was_min_space {
            self.was_min_space = true;
            self.notify_rounds_waiting(free_bytes, min_limit_gb).await;
        }
        false
    }

    /// The team of `task` when `task` is a reviewer with no pending review or second opinion asked of it.
    ///
    /// Teams without items (legacy or synthetic fixtures) and investigation tasks are excluded.
    fn reviewer_without_work(&self, task: &TaskId) -> Option<TeamId> {
        let found = self.parts.state.find_task(task)?;
        if found.role != Role::Reviewer
            || found.team.items().is_empty()
            || found.team.investigations().iter().any(|record| record.task == *task)
        {
            return None;
        }
        if start::pending_review(found.team, task).is_some()
            || crate::daemon::review::pending_opinion(found.team, task).is_some()
        {
            return None;
        }
        Some(found.team.id().clone())
    }

    /// Moves `task` to `Stopped` and logs a `reviewer_start` decision when it is a reviewer with no pending review or
    /// second opinion asked of it; returns `true` when it was stopped instead of started.
    async fn stop_reviewer_without_work(&mut self, task: &TaskId) -> Result<bool, OwnerError> {
        let Some(team) = self.reviewer_without_work(task) else {
            return Ok(false);
        };
        let mut events = Vec::new();
        self.move_idle(
            task,
            &team,
            TaskStatus::Stopped,
            agent_core::state::IdleCause::NoReview,
            &mut events,
        )?;
        self.save().await?;
        let now = Timestamp::now(&self.parts.clock)?;
        for kind in events {
            self.publish(now, kind);
        }
        self.publish_summary(now, &team);
        log_decision(
            "reviewer_start",
            &format!("task={task}"),
            "not started: no review is asked of it",
        );
        Ok(true)
    }

    /// Starts the run of `task`, or fails the task when it cannot be made ready.
    async fn start(&mut self, task: TaskId) -> Result<(), OwnerError> {
        let why = self.reasons.remove(&task);
        let explicitly_resumed = self.explicit_resumes.remove(&task);
        // An order of a cut that did not end its run in the daemon's own stop is not for this run.
        self.stop_causes.remove(&task);
        self.request_stops.remove(&task);
        self.commit_cuts.remove(&task);
        self.overdue_cuts.remove(&task);
        self.waits_told.retain(|(lead, _)| lead != &task);
        // What a wake-up noted is for the run it starts, and for no other.
        let woke = self
            .wake_notes
            .remove(&task)
            .filter(|_| matches!(why, Some(Why::Woken)));
        if !explicitly_resumed && self.stop_reviewer_without_work(&task).await? {
            return Ok(());
        }
        let rounds = round_state::rounds_for(&self.parts.state, &task, why.as_ref())?;
        if self.run_permit_of(&task, &rounds).await? == RunPermit::OutsideRound {
            return self
                .stop_outside_round(&task, &rounds, outside_round::When::Start)
                .await;
        }
        // A session above its agent's bound is started anew first, so that the briefing below is of the new session.
        if let Err(problem) = self.renew_for_context(&task).await {
            return self.fail_to_start(&task, error_chain(&problem)).await;
        }
        // So is a session of another account than the agent has now: a session belongs to its account.
        if let Err(problem) = self.renew_for_account(&task) {
            return self.fail_to_start(&task, error_chain(&problem)).await;
        }
        // The run works on the branch of its item, and a reviewer's run at the head its review was asked for.
        if let Err(problem) = self.prepare_worktree_for_run(&task).await {
            return self.fail_to_start(&task, error_chain(&problem)).await;
        }
        let briefing = match self.briefing_facts(&task).await {
            Ok(briefing) => briefing,
            Err(problem) => return self.fail_to_start(&task, error_chain(&problem)).await,
        };
        // The pull request of the task's item and its review are told to a new session only: the others keep their session.
        let review = match self.briefed_review(&task, why.as_ref(), briefing.is_some()) {
            Ok(review) => review,
            Err(problem) => return self.fail_to_start(&task, error_chain(&problem)).await,
        };
        let last_message = match self.briefed_last_message(&task, briefing.is_some()).await {
            Ok(message) => message,
            Err(problem) => return self.fail_to_start(&task, error_chain(&problem)).await,
        };
        let planned = Box::pin(self.plan_run(
            &task,
            why.as_ref(),
            briefing.as_ref().map(|gathered| gathered.briefed(&review)),
            last_message.as_ref(),
        ))
        .await;
        let mut plan = match planned {
            Ok(plan) => plan,
            Err(problem) => {
                if let Ok(located) = self.locate(&task) {
                    let span = tracing::error_span!("task", team = %located.team, task = %task);
                    let _entered = span.enter();
                    match &problem {
                        StartProblem::AgentGone { name } => {
                            tracing::error!(
                                event = LogEvent::ConfigurationNameMissing.as_str(),
                                kind = "agent",
                                name = %name,
                                "an agent in the state is gone from the configuration"
                            );
                        }
                        StartProblem::RepoGone { repo } => {
                            tracing::error!(
                                event = LogEvent::ConfigurationNameMissing.as_str(),
                                kind = "repo",
                                name = %repo,
                                "a repository in the state is gone from the configuration"
                            );
                        }
                        StartProblem::NoSuchTask { .. }
                        | StartProblem::NoWorktree { .. }
                        | StartProblem::WorktreeNotDirectory { .. }
                        | StartProblem::Path { .. }
                        | StartProblem::NumbersExhausted
                        | StartProblem::Prompt(_)
                        | StartProblem::Id(_)
                        | StartProblem::Answers(_)
                        | StartProblem::AnswersText(_)
                        | StartProblem::Team(_)
                        | StartProblem::Name(_)
                        | StartProblem::Branch(_)
                        | StartProblem::Session(_)
                        | StartProblem::Autopilot(_)
                        | StartProblem::Rounds(_)
                        | StartProblem::Split(_) => {}
                    }
                }
                return self.fail_to_start(&task, error_chain(&problem)).await;
            }
        };
        // A run without its selected profile must not start under other rules: only this task's start fails.
        if let Err(problem) = self.select_run_profile(&task, &mut plan.job).await {
            return self.fail_to_start(&task, error_chain(&problem)).await;
        }
        let reason = run_why(&self.parts.state, &task, why.as_ref());
        self.time_done_run(&task, &rounds).await;
        self.begin(&task, plan, rounds, (reason, woke)).await
    }

    /// Selects the run's filesystem profile from the authoritative bus investigation kind.
    async fn select_run_profile(&self, task: &TaskId, job: &mut agent_runtime::run::RunJob) -> Result<(), OwnerError> {
        let level = self.parts.settings.config.security().level();
        if level != agent_core::config::SecurityLevel::Strict || self.locate(task)?.role != Role::Investigator {
            return Ok(());
        }
        let open = self
            .parts
            .bus
            .inv_open()
            .await
            .map_err(|source| OwnerError::Bus { source })?;
        let kind = open
            .iter()
            .find(|inv| inv.inv_task.as_ref() == Some(task))
            .map(|inv| &inv.kind);
        job.sandbox_profile = agent_runtime::run::SandboxProfile::for_run(task, level, job.cli, kind);
        job.sandbox_profile
            .keep_strict_status(self.parts.store.home(), job, kind)
            .await
            .map_err(|source| OwnerError::StrictProfile(Box::new(source)))?;
        Ok(())
    }

    /// Records the start of the run of `plan`, which works for `rounds`, and hands it to the engine.
    async fn begin(
        &mut self,
        task: &TaskId,
        mut plan: Plan,
        rounds: Vec<RoundId>,
        (reason, woke): (RunWhy, Option<wakes::WakeNote>),
    ) -> Result<(), OwnerError> {
        let located = self.locate(task)?;
        let now = Timestamp::now(&self.parts.clock)?;
        let mut events = Vec::new();
        self.rearm_outside_round_notice(task, &plan.run, &rounds).await?;
        self.forget_worker_steps_of_another_item(task, &rounds).await?;
        self.copy_worker_ledger(task).await?;
        let seeded = self.seed_worker_plan(task, &rounds, &mut plan).await?;
        self.parts
            .state
            .begin_run(
                task,
                NewRun {
                    id: plan.run.clone(),
                    at: now,
                    session: plan.recorded_session.clone(),
                    rounds: rounds.clone(),
                },
            )
            .map_err(|source| OwnerError::BeginRun {
                task: task.clone(),
                source,
            })?;
        if !seeded.is_empty() {
            let (_, mut member) = self
                .parts
                .state
                .find_task_mut(task)
                .ok_or_else(|| OwnerError::LostTask { task: task.clone() })?;
            member.record_seeded_steps(seeded);
        }
        // A member that is started again for items its lead returned makes those returns rejections.
        self.confirm_returns(task, now)?;
        self.mark_lead_run(task, located.role).await;
        // The run's prompt has the reason it was sent back for its plan, if any: no later run is told it again.
        // So are the answers about its plan that no run asked for.
        if let Some((_, mut member)) = self.parts.state.find_task_mut(task) {
            let reason = member.take_plan_reason();
            let answers = member.take_unread_plan_answers();
            if reason.is_some() || answers.is_some() {
                tracing::debug!(
                    task = %task,
                    ?reason,
                    ?answers,
                    "the run is told what waited for it of its plan"
                );
            }
        }
        // Resolved before the task is committed as running: a failure here must not leave a running task without a job.
        let agent: AgentName = located.agent.parse()?;
        let account = self.account_of(&agent);
        events.push(EventKind::RunStarted {
            team: located.team.clone(),
            task: task.clone(),
            run: plan.run.clone(),
            rounds: rounds.clone(),
        });
        self.move_to(task, &located.team, TaskStatus::Running, &mut events)?;
        self.commit(task, &located, now, events, None).await?;
        // The run is in the state: the history is told before the engine can say anything about it.
        self.record_run_start(task, &plan, &rounds, reason, now);
        // The checkpoint of the opening is taken from the worktree as it is before the engine starts the agent in it.
        self.checkpoint_round_opened(task).await;
        if located.role == Role::Reviewer {
            self.review_job_started(task, &located.team).await;
        }
        // What the history queued before the run started (the start of a fix pass, an answer to a finding) is taken and
        // durable before the agent can change the worktree.
        self.flush_checkpoints().await;
        let rounds_field = rounds.iter().map(RoundId::as_str).collect::<Vec<_>>().join(",");
        let run_span = tracing::error_span!(
            "run",
            team = %located.team,
            rounds = %rounds_field,
            task = %task,
            run = %plan.run
        );
        {
            let _entered = run_span.enter();
            if let Some(note) = &woke {
                tracing::info!(
                    event = LogEvent::RunStarted.as_str(),
                    task = %task,
                    run = %plan.run,
                    agent = %located.agent,
                    why = "wake_up",
                    message_id = ?note.message.as_ref().map(|message| message.id),
                    from = note.message.as_ref().map_or("", |message| message.from.as_str()),
                    wake_ups = note.wake_ups,
                    "run started: the bus woke the agent for a message"
                );
            } else {
                tracing::info!(
                    event = LogEvent::RunStarted.as_str(),
                    task = %task,
                    run = %plan.run,
                    agent = %located.agent,
                    "run started"
                );
            }
        }
        Box::pin(self.start_owned_team_request(task, &plan.run)).await?;
        let sandbox = self.sandbox_context_for_task(task, &located);
        // The questions of the run are watched before it starts: a copy the human saves while it goes is then noticed.
        self.prepare_run_questions(task).await;
        self.spawn_job(task.clone(), plan.job, account, sandbox, run_span);
        Ok(())
    }

    /// Builds the [`SandboxRunContext`] for a team task: its agent, its repository checkout, and read-only places of
    /// every other task in the same team.
    fn sandbox_context_for_task(&self, task: &TaskId, located: &Located) -> Option<SandboxRunContext> {
        let agent = match AgentName::from_str(&located.agent) {
            Ok(parsed) => parsed,
            Err(error) => {
                // A participant name that is not a valid AgentName falls back to global sandbox mode in launch.
                tracing::debug!(%error, agent = %located.agent, "task participant is not an AgentName");
                return None;
            }
        };
        let home = self.parts.store.home();
        let teammate_places = match self.parts.state.team(&located.team) {
            Some(team) => {
                let mut places = Vec::new();
                for member in team
                    .crew()
                    .roster()
                    .into_iter()
                    .map(|(_, member)| member)
                    .chain(team.reviewers().iter())
                {
                    if member.task() == task {
                        continue;
                    }
                    if let Some(place) = Self::teammate_place(home, team.repo(), member.task()) {
                        places.push(place);
                    }
                }
                places
            }
            None => Vec::new(),
        };
        let base_branch = self
            .parts
            .state
            .team(&located.team)
            .and_then(|team| self.parts.settings.config.repo(team.repo()))
            .map(|repo| repo.base_branch.clone());
        Some(SandboxRunContext {
            agent,
            teammate_places,
            repo_checkout: None,
            base_branch,
        })
    }

    /// Builds the [`SandboxRunContext`] for a pool worker run: the worker agent, its requester's task directory and
    /// worktree as read-only places, and the team's repository checkout.
    pub(super) fn sandbox_context_for_worker(
        &self,
        worker: &AgentName,
        requester_task: &TaskId,
        repo: &agent_core::config::RepoName,
    ) -> SandboxRunContext {
        let home = self.parts.store.home();
        let mut teammate_places = Vec::new();
        if let Some(place) = Self::teammate_place(home, repo, requester_task) {
            teammate_places.push(place);
        }
        SandboxRunContext {
            agent: worker.clone(),
            teammate_places,
            repo_checkout: None,
            base_branch: self
                .parts
                .settings
                .config
                .repo(repo)
                .map(|repo| repo.base_branch.clone()),
        }
    }

    /// Converts a teammate's task directory and worktree into [`TeammatePlaces`], logging if a path is not valid UTF-8.
    fn teammate_place(
        home: &agent_runtime::store::Home,
        repo: &agent_core::config::RepoName,
        task: &TaskId,
    ) -> Option<TeammatePlaces> {
        let task_path = home.task_dir(task);
        let Some(task_str) = task_path.to_str() else {
            tracing::debug!(%task, "teammate task dir is not valid UTF-8");
            return None;
        };
        let task_dir = match AbsolutePath::from_str(task_str) {
            Ok(path) => path,
            Err(error) => {
                // Home paths are built from AbsolutePath; log and skip if an unexpected path occurs.
                tracing::debug!(%error, %task, "teammate task dir is not a valid AbsolutePath");
                return None;
            }
        };
        let worktree_path = home.worktree_dir(repo, task);
        let worktree = match worktree_path.to_str().map(AbsolutePath::from_str) {
            Some(Ok(path)) => Some(path),
            Some(Err(error)) => {
                tracing::debug!(%error, %task, "teammate worktree is not a valid AbsolutePath");
                None
            }
            None => {
                tracing::debug!(%task, "teammate worktree is not valid UTF-8");
                None
            }
        };
        Some(TeammatePlaces { task_dir, worktree })
    }

    /// The account the agent `name` runs with, from the configuration: `None` for an agent without one. An agent that
    /// the configuration no longer has is not found here either; the run of it was refused before it was planned.
    pub(super) fn account_of(&self, name: &AgentName) -> Option<AccountName> {
        let config = &self.parts.settings.config;
        match self.participant_of(name)? {
            Participant::Normal(agent) | Participant::Worker(agent) => config.agent(&agent)?.account.clone(),
            Participant::Investigator(agent) => config.investigator(&agent)?.account.clone(),
        }
    }

    /// Spawns `job` for `task` with `run_span`, for an agent that runs with `account` and optional `sandbox` context.
    pub(super) fn spawn_job(
        &mut self,
        task: TaskId,
        mut job: RunJob,
        account: Option<AccountName>,
        sandbox: Option<SandboxRunContext>,
        run_span: tracing::Span,
    ) {
        let settings_reporter = cli_settings::Reporter::new(
            self,
            &task,
            sandbox
                .as_ref()
                .map_or(job.identity.name(), |context| context.agent.as_str()),
        );
        self.request_runs.insert(task.clone(), job.run.clone());
        let engine = self.parts.engine.clone();
        let cancel = self.shutdown.child_token();
        self.cancels.insert(task.clone(), cancel.clone());
        let hold = WatchdogHold::new();
        self.holds.insert(task.clone(), hold.clone());
        let bus_inputs = std::sync::Arc::clone(&self.bus_inputs);
        // A new run starts with a hosted bus until its own launch says otherwise.
        super::bus_host::forget_failure(&self.bus_host_failures, &task);
        let bus_failures = std::sync::Arc::clone(&self.bus_host_failures);
        let home = self.parts.store.home().clone();
        let config = &self.parts.settings.config;
        let mode = sandbox.as_ref().map_or_else(
            || match job.identity.name().parse::<AgentName>() {
                Ok(name) => config.sandbox_mode_of(&name),
                Err(error) => {
                    tracing::debug!(%error, "using global sandbox mode for a display identity");
                    config.sandbox().mode()
                }
            },
            |ctx| config.sandbox_mode_of(&ctx.agent),
        );
        let dispatch = tracing::dispatcher::get_default(Clone::clone);
        let handle = self.runs.spawn(Scoped::new(
            async move {
                let host = super::bus_host::launch(&mut job, mode, &bus_inputs, &home, &cancel, &bus_failures).await?;
                let cleanup_job = job.clone();
                let result = engine
                    .run_held_with_sandbox(job, account.as_ref(), sandbox.as_ref(), &cancel, &hold)
                    .await;
                if let Err(EngineError::CliSettingsChanged { files }) = &result {
                    settings_reporter.report(&cleanup_job, files).await;
                }
                super::bus_host::finish(host, &cleanup_job, &home, &bus_failures).await;
                result
            }
            .instrument(run_span),
            dispatch,
        ));
        self.running.insert(handle.id(), task.clone());
        self.in_flight.insert(task);
    }

    /// Fails `task`, which could not be started, and tells the human why; its team learns it as of a run that ended
    /// without a status: the coordinator about a member, the requester about the request of a worker.
    async fn fail_to_start(&mut self, task: &TaskId, reason: String) -> Result<(), OwnerError> {
        let located = self.locate(task)?;
        {
            let span = tracing::error_span!("task", team = %located.team, task = %task);
            let _entered = span.enter();
            tracing::warn!(
                event = LogEvent::RunEndedWithoutStatus.as_str(),
                task = %task,
                %reason,
                "a run cannot be started"
            );
        }
        let now = Timestamp::now(&self.parts.clock)?;
        let mut events = Vec::new();
        self.move_to(task, &located.team, TaskStatus::Running, &mut events)?;
        self.move_to(task, &located.team, TaskStatus::Failed, &mut events)?;
        // No run exists for this failure: the record is told, because it cannot tell it from an earlier run's end.
        if let Some(mut team) = self.parts.state.team_mut(&located.team) {
            team.fail_activities_before_a_run(task, now);
        }
        self.commit(task, &located, now, events, Some(Notice::StartFailed { reason }))
            .await?;
        if let Some(pulls) = self.pulls.clone() {
            self.retry_opinion(&pulls, &located.team, task, agent_core::state::OpinionFailure::Failed)
                .await?;
        }
        self.after_run(task, &located, &RunEnd::NoStatus { exit_code: None }, None)
    }

    // ---- the end of a run -----------------------------------------------------------------------------------

    /// Applies the end of a run to its task.
    async fn settle_joined(
        &mut self,
        joined: Result<(JoinId, Result<RunVerdict, EngineError>), JoinError>,
    ) -> Result<(), OwnerError> {
        let mut failure_notice = match &joined {
            Ok((_, Err(EngineError::CliSettingsChanged { .. }))) => cli_settings::FailureNotice::SettingsReported,
            _ => cli_settings::FailureNotice::Generic,
        };
        let (id, outcome) = match joined {
            Ok((id, Ok(verdict))) => (id, Outcome::Verdict(Box::new(verdict))),
            Ok((id, Err(error))) => (id, Outcome::Failed(error_chain(&error))),
            Err(error) => {
                let id = error.id();
                (id, Outcome::Failed(error_chain(&RunTaskFailed(error))))
            }
        };
        let task = self.running.remove(&id).ok_or(OwnerError::UnknownRun { id })?;
        self.keep_run_readings().await?;
        let outcome = match self.task_git.check(&task) {
            Err(refusal) => {
                self.task_git.acknowledge(&task);
                // The replacement failure has not been reported by the settings reporter.
                failure_notice = cli_settings::FailureNotice::Generic;
                Outcome::Failed(refusal.failure_reason())
            }
            Ok(()) => outcome,
        };
        let mut owned = false;
        if let Some(run_id) = self.request_runs.remove(&task) {
            let stop_cause = if self.parts.state.find_task(&task).is_none() {
                let started = self.serving.get(&task).map(|served| served.started);
                self.record_pool_run_end(&run_id, started, &outcome)?;
                let cause = self.stop_causes.remove(&task);
                if let Some(cause) = cause
                    && matches!(&outcome, Outcome::Verdict(verdict)
                        if matches!(verdict.as_ref(), RunVerdict::Interrupted { .. }))
                {
                    tracing::info!(
                        event = LogEvent::RunEnded.as_str(),
                        task = %task,
                        run = %run_id,
                        end = ?RunEnd::Stopped,
                        cause = cause.as_str(),
                        "run ended"
                    );
                }
                cause
            } else {
                self.stop_causes.get(&task).copied()
            };
            owned = self.settle_owned_run(&task, &run_id, &outcome, stop_cause).await?;
        }
        self.in_flight.remove(&task);
        self.pool_dispatch.first_runs.remove(&task);
        self.cancels.remove(&task);
        self.holds.remove(&task);
        if self.parts.state.find_task(&task).is_none() && !self.serving.contains_key(&task) {
            self.discard_run_limit_hit(&task);
            self.pool_dispatch.run_teams.remove(&task);
            self.request_stops.remove(&task);
            return Ok(());
        }
        if self.parts.state.find_task(&task).is_none()
            && let Some(served) = self.serving.remove(&task)
        {
            self.discard_run_limit_hit(&task);
            self.pool_dispatch.run_teams.remove(&task);
            self.request_stops.remove(&task);
            return self.settle_pool_worker_run(&task, &served, outcome);
        }
        let result = match outcome {
            Outcome::Verdict(verdict) => match *verdict {
                RunVerdict::Finished(run) if owned => {
                    let located = self.locate(&task)?;
                    self.finish(
                        &task,
                        located,
                        *run,
                        Settled::Status(TaskStatus::Waiting),
                        plan::PlanHeld::No,
                    )
                    .await
                }
                RunVerdict::Finished(run) => self.finished(&task, *run).await,
                RunVerdict::Interrupted { session } => self.interrupted(&task, session).await,
            },
            Outcome::Failed(reason) => self.fail_run(&task, reason, failure_notice).await,
        };
        self.request_stops.remove(&task);
        if !self.parked.contains_key(&task) {
            self.release_run_worktree_targets(&task);
        }
        result
    }

    /// Releases any deferred round target removal or low-disk reviewer target removal once `task` has finished both its
    /// CLI run and any parked plan command checks.
    pub(super) fn release_run_worktree_targets(&mut self, task: &TaskId) {
        self.release_deferred_target(task);
        let free_bytes = self.check_free_space();
        match self.locate(task) {
            Ok(located) if located.role == Role::Reviewer => {
                let low_limit_bytes = self.parts.settings.config.disk().low_free_gb.saturating_mul(GIBIBYTE);
                if let Some(free) = free_bytes
                    && free < low_limit_bytes
                    && !self.pending_removals.contains(task)
                    && let Some(team) = self.parts.state.team(&located.team)
                {
                    let worktree_dir = self.parts.store.home().worktree_dir(team.repo(), task);
                    self.remove_target(task, &worktree_dir);
                }
            }
            Ok(_) => {}
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::GitCallFailed.as_str(),
                    task = %task,
                    error = %error_chain(&error),
                    "cannot tell whether the finished run's task reviews: its build directory is not released"
                );
            }
        }
    }

    /// Drains pending Git boundary refusals: cancels any running task so `settle_joined` fails it, and fails idle or
    /// terminal tasks directly without manufacturing a run.
    async fn drain_git_refusals(&mut self) -> Result<(), OwnerError> {
        for refusal in self.task_git.pending() {
            if let Some(cancel) = self.cancels.get(&refusal.task) {
                cancel.cancel();
                self.task_git.acknowledge(&refusal.task);
                continue;
            }
            self.fail_task_git_boundary(&refusal).await?;
            self.task_git.acknowledge(&refusal.task);
        }
        Ok(())
    }

    /// Fails a task after a daemon Git boundary refusal when it has no active run, preserving completed run history and
    /// avoiding duplicate notices if it already failed.
    async fn fail_task_git_boundary(
        &mut self,
        refusal: &agent_runtime::git::task::TaskGitRefusal,
    ) -> Result<(), OwnerError> {
        let task = &refusal.task;
        let Ok(located) = self.locate(task) else {
            return Ok(());
        };
        if self
            .parts
            .state
            .find_task(task)
            .is_some_and(|found| found.member.current_run().is_some())
        {
            return self.failed(task, refusal.failure_reason()).await;
        }
        let rounds = self
            .rounds_of_tasks(std::slice::from_ref(task))
            .iter()
            .map(RoundId::as_str)
            .collect::<Vec<_>>()
            .join(",");
        let (from, changed) = {
            let (_, mut member) = self.member_mut(task)?;
            let from = member.status();
            let changed = member.fail_git_boundary();
            (from, changed)
        };
        if !changed {
            return Ok(());
        }
        self.halts.remove(task);
        self.hangs.remove(task);
        self.parts.state.sync_queued();
        self.parts.state.release_task_from_account(task);
        {
            let span = tracing::error_span!("task", team = %located.team, rounds = %rounds, task = %task);
            let _entered = span.enter();
            tracing::info!(
                event = LogEvent::TaskStatusChanged.as_str(),
                from = %from.as_str(),
                to = %TaskStatus::Failed.as_str(),
                "task status changed"
            );
        }
        self.forget_check_build(task);
        let now = Timestamp::now(&self.parts.clock)?;
        let events = vec![EventKind::TaskStatus {
            team: located.team.clone(),
            task: task.clone(),
            status: TaskStatus::Failed,
        }];
        self.commit(
            task,
            &located,
            now,
            events,
            Some(Notice::RunFailed {
                reason: refusal.failure_reason(),
            }),
        )
        .await?;
        self.after_run(task, &located, &RunEnd::NoStatus { exit_code: None }, None)
    }

    /// A run that could not be carried out: its task fails.
    async fn failed(&mut self, task: &TaskId, reason: String) -> Result<(), OwnerError> {
        self.fail_run(task, reason, cli_settings::FailureNotice::Generic).await
    }

    /// Fails a run; a settings failure already sent its specific notice before joining.
    async fn fail_run(
        &mut self,
        task: &TaskId,
        reason: String,
        notice: cli_settings::FailureNotice,
    ) -> Result<(), OwnerError> {
        self.discard_run_limit_hit(task);
        // Ordinary tasks remain failed; an unanswered opinion retains its bounded replacement request.
        self.halts.remove(task);
        let located = self.locate(task)?;
        {
            let span = tracing::error_span!("task", team = %located.team, task = %task);
            let _entered = span.enter();
            tracing::warn!(
                event = LogEvent::RunEndedWithoutStatus.as_str(),
                task = %task,
                %reason,
                "a run failed"
            );
        }
        let now = Timestamp::now(&self.parts.clock)?;
        let mut events = Vec::new();
        self.end_run(
            task,
            &located.team,
            now,
            RunEnd::NoStatus { exit_code: None },
            false,
            None,
            &mut events,
        )?;
        self.move_to(task, &located.team, TaskStatus::Failed, &mut events)?;
        self.hangs.remove(task);
        self.commit(
            task,
            &located,
            now,
            events,
            match notice {
                cli_settings::FailureNotice::Generic => Some(Notice::RunFailed { reason }),
                cli_settings::FailureNotice::SettingsReported => None,
            },
        )
        .await?;
        if let Some(pulls) = self.pulls.clone() {
            self.retry_opinion(&pulls, &located.team, task, agent_core::state::OpinionFailure::Failed)
                .await?;
        }
        self.after_run(task, &located, &RunEnd::NoStatus { exit_code: None }, None)
    }

    /// A run that was stopped: by the human, whose word sets the status of the task, or because the daemon shuts down, when
    /// the run is recorded as interrupted and queued, unless its no-status retry budget is exhausted and the ladder has no
    /// new session for it.
    async fn interrupted(&mut self, task: &TaskId, session: Option<CliSessionId>) -> Result<(), OwnerError> {
        let located = self.locate(task)?;
        let now = Timestamp::now(&self.parts.clock)?;
        let mut events = Vec::new();
        let unnamed = session.is_none();
        self.attach_session(task, session)?;
        if unnamed {
            self.forget_unnamed_session(task)?;
        }
        if located.role == Role::Worker
            && (self.stop_causes.get(task) == Some(&StopCause::WorkerSeconds) || self.request_stops.contains(task))
        {
            self.end_run(task, &located.team, now, RunEnd::Stopped, false, None, &mut events)?;
            self.move_maybe_idle(task, &located.team, TaskStatus::Waiting, None, &mut events)?;
            self.commit(task, &located, now, events, None).await?;
            return self.after_run(task, &located, &RunEnd::Stopped, None);
        }
        // The order is for the run the cut ended; a human's stop of the task meanwhile drops it.
        let order = self.commit_cuts.remove(task);
        let overdue = self.overdue_cuts.remove(task);
        self.done_exempt.remove(task);
        let Some(halt) = self.halts.remove(task) else {
            if let Some(cut) = overdue {
                return self.hand_over_overdue(task, &located, now, cut, events).await;
            }
            if let Some(order) = order {
                return self.resume_after_cut(task, &located, now, order, events).await;
            }
            self.end_run(
                task,
                &located.team,
                now,
                RunEnd::NoStatus { exit_code: None },
                false,
                None,
                &mut events,
            )?;
            if located.role == Role::Investigator {
                self.move_to(task, &located.team, TaskStatus::Queued, &mut events)?;
                return self.commit(task, &located, now, events, None).await;
            }
            // The stop is the daemon's own cut: a new session begins before the endings without a status are counted, so
            // the cut is no retry of the session it ends.
            self.begin_session_after_stop(task, &located)?;
            let found = self
                .parts
                .state
                .find_task(task)
                .ok_or_else(|| OwnerError::LostTask { task: task.clone() })?;
            let mut status = interrupted_status(located.role, found.member);
            // The retries of the session are used up (with `[restart] session = "same"`, or for a worker): the ladder may
            // still start the task in a new session, or another agent or the lead take it over.
            let failed = status == TaskStatus::Failed;
            if failed {
                match self.restart_anew(task, &located)? {
                    Step::NewSession | Step::HandedOver => status = TaskStatus::Queued,
                    Step::ToLead => status = TaskStatus::Stopped,
                    Step::Waits => status = TaskStatus::Paused,
                    Step::SameSession | Step::Failed => {}
                }
            }
            let cause = (status == TaskStatus::Stopped).then_some(agent_core::state::IdleCause::WorkToLead);
            self.move_maybe_idle(task, &located.team, status, cause, &mut events)?;
            let notice = (status == TaskStatus::Failed).then_some(Notice::NoStatus { exit: None });
            self.commit(task, &located, now, events, notice).await?;
            // The lead is told of a failed task, and of a member's work that is its own now.
            if failed && !matches!(status, TaskStatus::Queued | TaskStatus::Paused) {
                self.after_run(task, &located, &RunEnd::NoStatus { exit_code: None }, None)?;
            }
            return Ok(());
        };
        let raw_stop_cause = self.stop_causes.get(task).copied();
        let stop_cause = raw_stop_cause.filter(|cause| *cause != StopCause::Human);
        self.end_run(task, &located.team, now, RunEnd::Stopped, false, None, &mut events)?;
        let halted = halted_status(halt);
        let cause = (halted == TaskStatus::Stopped).then_some(agent_core::state::IdleCause::Stopped(
            raw_stop_cause.unwrap_or(StopCause::Human),
        ));
        self.move_maybe_idle(task, &located.team, halted, cause, &mut events)?;
        self.note_human_pause(task, Some(halt), halted, now);
        self.hangs.remove(task);
        self.commit(task, &located, now, events, None).await?;
        if located.role == Role::Investigator {
            return self
                .investigation_ended_with_cause(task, &located, &RunEnd::Stopped, None, stop_cause)
                .await;
        }
        self.after_run(task, &located, &RunEnd::Stopped, None)
    }

    /// Retains the lead's bounded fix response alongside its verification context.
    fn remember_fix_message(
        &mut self,
        task: &TaskId,
        located: &Located,
        message: Option<&str>,
    ) -> Result<(), OwnerError> {
        if let Some(message) = message
            && let Some(mut team) = self.parts.state.team_mut(&located.team)
        {
            let current = team
                .find(task)
                .and_then(|(_, member)| member.runs().last())
                .and_then(|run| super::merge::fix_run_pull(&team, run));
            let ids: Vec<_> = team
                .items()
                .iter()
                .filter(|item| super::merge::pull_of(item).is_some_and(|pr| Some(pr) == current))
                .map(agent_core::state::ItemProgress::id)
                .collect();
            for id in ids {
                let mut item = team.item_mut(id).ok_or_else(|| OwnerError::LostItem {
                    team: located.team.clone(),
                    item: id,
                })?;
                if matches!(item.phase(), agent_core::state::ItemPhase::Fixing { assignee, .. }
                    if assignee.as_str() == located.agent)
                    && let Some(context) = item.findings_mut().and_then(|ledger| ledger.verification_mut())
                {
                    context.lead_message =
                        Some(message.chars().take(crate::daemon::review::MAX_REPORT_CHARS).collect());
                }
            }
        }
        Ok(())
    }

    /// When a run reported `STATUS: EXCLUDED`, verifies on the bus that the member is indeed excluded. Returns the
    /// corrected `RunEnd`: the original when the bus shows `Excluded`, or `NoStatus` when it does not, the task is
    /// not a member, or the bus cannot be read. A correction is logged as `excluded_not_on_bus` in the span of the
    /// settled run, with the member's state on the bus as `bus_state`: its `MemberState`, `absent` for a run that is
    /// not a member's or a member the bus does not list, `unreadable` when the bus or the agent's name cannot be read.
    async fn verify_excluded(&mut self, task: &TaskId, located: &Located, end: &RunEnd) -> RunEnd {
        let RunEnd::Reported {
            outcome: RunOutcome::Excluded,
        } = end
        else {
            return end.clone();
        };
        let standing = self.bus_standing_of_member(located).await;
        if standing == BusStanding::Listed(MemberState::Excluded) {
            return end.clone();
        }
        let span = self.settle_span_of(task, &located.team);
        let _entered = span.enter();
        tracing::warn!(
            event = LogEvent::ExcludedNotOnBus.as_str(),
            task = %task,
            role = ?located.role,
            bus_state = %standing.word(),
            cause = %standing.cause(),
            "a run reported STATUS: EXCLUDED while the bus does not show the member as excluded"
        );
        RunEnd::NoStatus { exit_code: None }
    }

    /// Where the member of `located` stands on the bus (see [`Owner::verify_excluded`]).
    async fn bus_standing_of_member(&self, located: &Located) -> BusStanding {
        if located.role != Role::Member {
            return BusStanding::Absent;
        }
        let agent_name: AgentName = match located.agent.parse() {
            Ok(name) => name,
            Err(error) => {
                return BusStanding::Unreadable {
                    cause: error_chain(&error),
                };
            }
        };
        match self.parts.bus.team_get(&located.team).await {
            Ok(bus_team) => match bus_team.members.get(&agent_name) {
                Some(member) => BusStanding::Listed(member.state),
                None => BusStanding::Absent,
            },
            Err(error) => BusStanding::Unreadable {
                cause: error_chain(&error),
            },
        }
    }

    /// A run that went to its end: its task goes where the end says. The end waits for the command checks of the plan
    /// when there are some: the run is then parked, and [`Owner::check_batch_done`] finishes it.
    async fn finished(&mut self, task: &TaskId, mut run: FinishedRun) -> Result<(), OwnerError> {
        let located = self.locate(task)?;
        self.keep_plan_out_of_delivery(task, &located).await;
        if let Err(refusal) = self.task_git.check(task) {
            return self.fail_task_git_refusal(task, refusal.failure_reason()).await;
        }
        self.attach_session(task, run.session.clone())?;
        self.remember_fix_message(task, &located, run.final_message.as_deref())?;
        // The run's description is trusted only through its copy, taken now that the run ended.
        self.parts.store.intake_run_inputs(task).await?;
        let reported_end = run.classified.end.clone();
        run.classified.end = self.verify_excluded(task, &located, &reported_end).await;
        if let Some((number, why)) = self.unasked_question(task, &located, &run.classified.end).await {
            run.classified.end = RunEnd::Reported {
                outcome: RunOutcome::Questions,
            };
            log_decision(
                "unasked_questions",
                &task.as_str(),
                &format!("number={number}, why={why:?}, reported={reported_end:?}"),
            );
        }
        match run.classified.end {
            RunEnd::Reported {
                outcome: RunOutcome::Questions,
            } => {}
            // No question waits for a save after other outcomes.
            _ => self.release_watch(task),
        }
        let settled = settle(
            located.role,
            &run.classified.end,
            run.classified.pause.as_ref(),
            run.final_message.as_deref(),
        );
        let settled = self.solo_waits_for_its_items(located.role, &located.team, settled);
        let settled = self.reviewer_waits(located.role, &located.team, settled);
        let (settled, held) = match self
            .split_at_end(task, &located, run.final_message.as_deref(), &settled)
            .await?
        {
            Some(settled) => (settled, plan::PlanHeld::Yes),
            None => match self
                .plan_step_at_end(task, &located, &run.classified.end, settled)
                .await?
            {
                plan::PlanStep::Done(settled, held) => (settled, held),
                plan::PlanStep::Waiting(wait, job) => {
                    // Persist the unsettled finished run before spawning its background command checks, so a crash
                    // while checks run never loses the finished run or re-runs the agent CLI.
                    let run_id = wait.run.clone().or_else(|| {
                        self.parts
                            .state
                            .find_task(task)
                            .and_then(|found| found.member.current_run().map(|current| current.id().clone()))
                    });
                    if let Some(run_id) = run_id {
                        let ended_at = match self
                            .parts
                            .state
                            .find_task(task)
                            .and_then(|found| found.member.plan_running_check())
                            .and_then(|check| check.ended_at)
                            .map_or_else(|| Timestamp::now(&self.parts.clock), Ok)
                        {
                            Ok(ended_at) => ended_at,
                            Err(error) => {
                                job.close().await;
                                return Err(error.into());
                            }
                        };
                        if let Some((_, mut member)) = self.parts.state.find_task_mut(task) {
                            member.set_plan_running_check(Some(agent_core::state::RunningPlanCheck {
                                run: run_id,
                                end: run.classified.end.clone(),
                                pause: run.classified.pause.clone(),
                                made_progress: run.progress == Progress::Made,
                                final_message: run.final_message.clone(),
                                ended_at: Some(ended_at),
                            }));
                            if let Err(error) = self.save().await {
                                job.close().await;
                                return Err(error);
                            }
                        }
                    }
                    let abort = self.start_command_checks(task, *job);
                    self.parked.insert(
                        task.clone(),
                        plan::Parked {
                            located,
                            run,
                            wait: *wait,
                            abort,
                        },
                    );
                    return Ok(());
                }
            },
        };
        self.finish(task, located, run, settled, held).await
    }

    /// The timestamp recorded for the end of `task`'s finished run: the parked check's end time if one was saved,
    /// otherwise now.
    fn finish_timestamp(&self, task: &TaskId) -> Result<Timestamp, OwnerError> {
        match self
            .parts
            .state
            .find_task(task)
            .and_then(|found| found.member.plan_running_check())
            .and_then(|check| check.ended_at)
        {
            Some(at) => Ok(at),
            None => Ok(Timestamp::now(&self.parts.clock)?),
        }
    }

    /// Ends a run of `task` that went to its end, with what its end and its plan decided: the status of the task, the
    /// commit of its state and the report of the end.
    async fn finish(
        &mut self,
        task: &TaskId,
        located: Located,
        run: FinishedRun,
        settled: Settled,
        held: plan::PlanHeld,
    ) -> Result<(), OwnerError> {
        let now = self.finish_timestamp(task)?;
        let mut events = Vec::new();
        let settle_span = self.settle_span_of(task, &located.team);
        {
            let _entered = settle_span.enter();
            log_decision(
                "settle",
                &format!("role={:?}, end={:?}", located.role, run.classified.end),
                &format!("{settled:?}"),
            );
        }
        // The human asked for a stop or a pause while the run was ending by itself: their word wins where it can. Over a
        // limit's pause or a hang it wins entirely: the run ended by the human's word, with no wake-up, no strike and no
        // notice of a pause that nobody waits for.
        let halt = self.halts.remove(task);
        let overruled = halt.filter(|_| {
            located.role == Role::Investigator
                || matches!(
                    settled,
                    Settled::Paused(_) | Settled::Hung | Settled::TurnLimit | Settled::NoStatus { .. }
                )
        });
        let end = if overruled.is_some() {
            RunEnd::Stopped
        } else {
            run.classified.end.clone()
        };
        let limit_hit = self.parts.engine.take_run_limit_hit(task);
        if overruled.is_some() {
            self.clear_run_limit_hit_marker(task).await;
        } else {
            let _entered = settle_span.enter();
            log_unusual_end(&end, limit_hit);
        }
        let stop_cause = self.stop_causes.get(task).copied();
        let stop_kind = finish_stop_kind(&settled);
        let recorded_limit_hit = overruled.is_none().then_some(limit_hit).flatten();
        let input = EndRunRecordInput {
            task,
            team: &located.team,
            at: now,
            end: end.clone(),
            used_tool: run.used_tool,
            final_message: run.final_message.as_deref(),
            limit_hit: recorded_limit_hit,
        };
        self.end_run_recorded(input, &mut events)?;
        if let Some((_, mut member)) = self.parts.state.find_task_mut(task) {
            member.set_plan_running_check(None);
        }
        let (status, notice) = if let Some(halt) = overruled {
            self.hangs.remove(task);
            self.wakes.remove(task);
            self.parts.state.record_limit_refusals(task.clone(), 0);
            (halted_status(halt), None)
        } else {
            let ended = Ended {
                task,
                located: &located,
                now,
                settled,
                progress: run.progress,
                end: end.clone(),
                used_tool: run.used_tool,
            };
            let (status, notice) = self
                .settled_status(ended, &mut events)
                .instrument(settle_span.clone())
                .await?;
            (status, apply_limit_hit_notice(notice, limit_hit))
        };
        let status = halt.map_or(status, |halt| after_halt(halt, status));
        let cause = idle_cause_for_finish(status, halt, stop_cause, stop_kind, &run.classified.end, located.role);
        self.move_maybe_idle(task, &located.team, status, cause, &mut events)?;
        self.note_human_pause(task, halt, status, now);
        if status == TaskStatus::Waiting {
            self.settle_finished_wake(task, &located.team).await?;
        }
        if matches!(located.role, Role::Solo | Role::Coordinator)
            && let Some(pulls) = self.pulls.clone()
        {
            let mut look = teams::Look::default();
            self.read_fix_responses(&pulls, &located.team, &mut look).await?;
            events.extend(look.events);
        }
        // The returns of a lead are recorded before its run is saved as ended: a restart cannot keep the one and lose the other.
        if located.role == Role::Coordinator
            && let RunEnd::Reported {
                outcome: outcome @ (RunOutcome::Sleeping | RunOutcome::Done),
            } = &end
            && let Some(message) = run.final_message.as_deref()
        {
            self.read_returns(task, &located, *outcome, message).await?;
        }
        self.commit(task, &located, now, events, notice).await?;
        self.report_reminder(task, &located).await;
        self.report_the_end(task, &located, &end, run.final_message.as_deref(), held, stop_cause)
            .await?;
        // After the report: the team has been told the task asks, as it is told for every end with questions.
        self.adopt_answers_saved_during_the_run(task).await
    }

    /// Cleans up and fails a finished run whose git boundary check refused it.
    async fn fail_task_git_refusal(&mut self, task: &TaskId, reason: String) -> Result<(), OwnerError> {
        self.discard_run_limit_hit(task);
        self.task_git.acknowledge(task);
        self.release_watch(task);
        self.failed(task, reason).await
    }

    /// Drains any recorded cgroup limit hit for a run that will not reach [`Self::finish`].
    fn discard_run_limit_hit(&self, task: &TaskId) {
        if let Some(hit) = self.parts.engine.take_run_limit_hit(task) {
            tracing::debug!(task = %task, limit_hit = %hit.message(), "discarded run limit hit on early exit");
        }
    }

    /// Removes `tasks/<task>/run-limit-hit` when an overruled run must not report a cgroup limit hit in `agent status`.
    async fn clear_run_limit_hit_marker(&self, task: &TaskId) {
        let path = self.parts.store.home().task_run_limit_hit_file(task);
        if let Err(error) = tokio::fs::remove_file(&path).await
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(
                event = LogEvent::RunCgroupFailed.as_str(),
                task = %task,
                path = %path.display(),
                error = %error,
                "failed to remove run limit hit marker for overruled run"
            );
        }
    }

    /// Puts `message` on the bus for `recipient` under the harness's own name.
    ///
    /// # Errors
    /// [`OwnerError::Name`] when the name of the harness is not an agent name, and the bus's own error when the bus
    /// refuses the message.
    async fn send_from_harness(&self, recipient: &Recipient, message: &Outgoing) -> Result<(), OwnerError> {
        let from = AgentName::from_str(BUS_SENDER)?;
        match self.parts.bus.send(&from, recipient, message).await {
            Ok(_sent) => Ok(()),
            Err(source) => Err(OwnerError::Bus { source }),
        }
    }

    /// Puts the reminders of Serena that came due while runs went on on the bus, as soon as the engine has recorded them:
    /// the agent reads one at its next call of the bus, in the run that made the searches. The run is neither stopped nor
    /// restarted. A reminder that hits a retryable failure (such as a bus outage) is tried again at the next turn, a
    /// bounded number of times; a reminder the bus takes or refuses on domain grounds is settled once and not retried.
    pub(super) async fn deliver_due_reminders(&mut self) {
        for due in self.parts.engine.take_due_reminders() {
            self.reminders.offer(due);
        }
        self.deliver_waiting_reminders().await;
    }

    /// Puts the reminder of Serena that the history holds for the run of `task` that ended on the bus, unless it went out
    /// while the run went on ([`Owner::deliver_due_reminders`]): what the engine recorded after its last hand-over to the
    /// daemon, or before a restart of the daemon, still goes out at the end of the run.
    ///
    /// The reminder goes out after the records of the run are saved. A history that cannot be read or a bus that refuses
    /// the message leaves the reminder out and changes nothing else about the end of the run.
    async fn report_reminder(&mut self, task: &TaskId, located: &Located) {
        let Some(run) = self.last_run_of(task) else {
            return;
        };
        self.offer_recorded_reminder(task, &located.team, &run).await;
        self.deliver_waiting_reminders().await;
    }

    /// The latest run of `task` in the state, if it has had one.
    fn last_run_of(&self, task: &TaskId) -> Option<RunId> {
        self.parts
            .state
            .find_task(task)
            .and_then(|found| found.member.runs().last().map(|last| last.id().clone()))
    }

    /// Puts the reminders of Serena the history holds for the last runs of the tasks that are not done on the bus, when
    /// the daemon starts: a daemon that went down between the engine's record of a reminder and its hand-over to the bus
    /// forgot it, and the engine of the new daemon counts the session as reminded. The mark a run's directory keeps for a
    /// reminder the bus took ([`reminder::is_told`]) keeps one the old daemon put there from going out again.
    async fn offer_reminders_left_by_a_restart(&mut self) {
        let runs: Vec<(TaskId, TeamId, RunId)> = self
            .parts
            .state
            .teams()
            .iter()
            .flat_map(|team| {
                team.crew()
                    .roster()
                    .into_iter()
                    .filter(|(_, member)| member.status() != TaskStatus::Done)
                    .filter_map(|(_, member)| {
                        let run = member.runs().last()?.id().clone();
                        Some((member.task().clone(), team.id().clone(), run))
                    })
                    .collect::<Vec<_>>()
            })
            .collect();
        for (task, team, run) in runs {
            self.offer_recorded_reminder(&task, &team, &run).await;
        }
        self.deliver_waiting_reminders().await;
    }

    /// Offers the reminder the history holds for `run` of `task`, which has not been told yet, to the backlog.
    async fn offer_recorded_reminder(&mut self, task: &TaskId, team: &TeamId, run: &RunId) {
        match reminder::is_told(self.parts.store.home(), task, run).await {
            Ok(true) => return,
            Ok(false) => {}
            Err(error) => {
                // The look only spares a reminder that was told the work of being rendered: the claim made before the
                // bus is asked is the guard, so a look that fails goes on to it, and a mark in doubt sends nothing there.
                tracing::warn!(
                    event = LogEvent::DaemonTaskFailed.as_str(),
                    task = %task,
                    run = %run,
                    operation = "serena_reminder",
                    error = %error_chain(&error),
                    "the mark of the reminder of Serena cannot be looked for: the claim of the reminder decides"
                );
            }
        }
        let Some((searches, cli)) = self.reminder_of_run(task, team, run).await else {
            return;
        };
        self.reminders.offer(DueReminder {
            task: task.clone(),
            run: run.clone(),
            cli,
            searches,
        });
    }

    /// Tries every reminder of Serena that waits. A reminder is claimed before the bus is asked ([`reminder::claim`]), so
    /// that a restart between the two never sends it twice; the bus's taking it is what makes it delivered. A domain
    /// refusal of the bus logs once and drops the reminder without retrying; an outage or rendering failure gives its
    /// claim back and stays for the next turn, and one that failed too often is left to the end of its run, which reads
    /// it from the history again. One that cannot be claimed is not put on the bus.
    async fn deliver_waiting_reminders(&mut self) {
        for attempt in self.reminders.take() {
            match reminder::claim(self.parts.store.home(), &attempt.due.task, &attempt.due.run).await {
                Ok(reminder::Claim::Taken) => {}
                Ok(reminder::Claim::AlreadyTold) => {
                    // The run's reminder was claimed before: by an earlier daemon, which may have put it on the bus.
                    self.reminders.delivered(&attempt);
                    continue;
                }
                Err(error) => {
                    self.reminder_failed(
                        attempt,
                        &error_chain(&error),
                        "the mark of the reminder of Serena cannot be made: it is not put on the bus",
                    );
                    continue;
                }
            }
            let Err(error) = self.put_reminder_on_bus(&attempt.due).await else {
                self.reminders.delivered(&attempt);
                continue;
            };
            error.log(&attempt.due);
            match error {
                reminder::PutError::Refused { .. } => {
                    // Keep the claim and mark the run handled in the backlog so a domain refusal is not retried on
                    // later turns, at the end of the run, or after a restart.
                    self.reminders.delivered(&attempt);
                }
                reminder::PutError::Text { .. }
                | reminder::PutError::Recipient { .. }
                | reminder::PutError::Bus { .. } => {
                    self.give_the_claim_back(&attempt.due).await;
                    self.reminder_failed(
                        attempt,
                        "",
                        "the reminder of Serena was not delivered: the end of its run tries once more",
                    );
                }
            }
        }
    }

    /// Records that the reminder `attempt` failed, and logs `reason` with the cause `error` (empty when the bus call logged
    /// it) when it was the last try.
    fn reminder_failed(&mut self, attempt: reminder::Attempt, error: &str, reason: &str) {
        let (task, run, failures) = (attempt.due.task.clone(), attempt.due.run.clone(), attempt.failures);
        if self.reminders.failed(attempt) == reminder::Failed::GaveUp {
            tracing::warn!(
                event = LogEvent::DaemonTaskFailed.as_str(),
                task = %task,
                run = %run,
                operation = "serena_reminder",
                attempts = failures.saturating_add(1),
                error,
                "{reason}"
            );
        }
    }

    /// Takes the claim of the reminder `due` away after a retryable failure (not a domain refusal), so that the next try
    /// can claim it again.
    async fn give_the_claim_back(&self, due: &DueReminder) {
        if let Err(error) = reminder::release(self.parts.store.home(), &due.task, &due.run).await {
            // Without its claim given back the run's reminder is not tried again: it is lost, never sent twice.
            tracing::warn!(
                event = LogEvent::DaemonTaskFailed.as_str(),
                task = %due.task,
                run = %due.run,
                operation = "serena_reminder",
                error = %error_chain(&error),
                "the claim of the reminder of Serena cannot be given back: the reminder is not tried again"
            );
        }
    }

    /// Puts the text of the reminder for `due.searches` searches of code on the bus for `due.task`. It is the engine's log
    /// event `serena_reminded` that tells the human a reminder was due; the caller tells what went wrong on the way.
    ///
    /// # Errors
    /// [`reminder::PutError`] when the reminder cannot be rendered, has no recipient or is refused by the bus.
    async fn put_reminder_on_bus(&self, due: &DueReminder) -> Result<(), reminder::PutError> {
        let text =
            reminder::text(due.searches, &self.parts.texts).map_err(|source| reminder::PutError::Text { source })?;
        let recipient = self
            .recipient_of(&due.task)
            .map_err(|source| reminder::PutError::Recipient { source })?;
        self.send_from_harness(&recipient, &Outgoing::Chat { text })
            .await
            .map_err(|source| match source {
                OwnerError::Bus { source } if investigation_delivery::is_refusal(&source) => {
                    reminder::PutError::Refused { source }
                }
                source => reminder::PutError::Bus { source },
            })
    }

    /// The count of searches and the model CLI of the reminder the history holds for the run of `task` that ended; `None`
    /// when the run was not reminded, and when the history cannot be read then, which is logged.
    async fn reminder_of_run(&self, task: &TaskId, team: &TeamId, run: &RunId) -> Option<(u64, CliKind)> {
        let run = run.clone();
        let path = self.parts.store.home().history_file();
        let team = team.clone();
        // The reminder of a session goes out after its run ended: the reminder of the run is the one recorded by then.
        let asked = move || -> Result<Option<(u64, CliKind)>, reminder::ReadError> {
            reminder::reminder_of(&Reader::open(&path)?, &run, &team)
        };
        match tokio::task::spawn_blocking(asked).await {
            Ok(Ok(found)) => found,
            Ok(Err(error)) => {
                tracing::warn!(
                    event = LogEvent::HistoryRecordIncomplete.as_str(),
                    task = %task,
                    error = %error_chain(&error),
                    "the history of the team cannot be read: the reminder of Serena of its run is not delivered"
                );
                None
            }
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::HistoryRecordIncomplete.as_str(),
                    task = %task,
                    error = %error_chain(&error),
                    "the read of the history of the team failed: the reminder of Serena of its run is not delivered"
                );
                None
            }
        }
    }

    /// What the end `end` of a run of `task`, whose agent said `message` last, means beyond its task's status: a
    /// coordinator's delivery claim, a reviewer's review, an opinion to ask again, and the others of the team told; a run
    /// held back for its plan tells nobody it is done.
    async fn report_the_end(
        &mut self,
        task: &TaskId,
        located: &Located,
        end: &RunEnd,
        message: Option<&str>,
        held: plan::PlanHeld,
        cause: Option<StopCause>,
    ) -> Result<(), OwnerError> {
        if located.role == Role::Coordinator
            && matches!(
                end,
                RunEnd::Reported {
                    outcome: RunOutcome::Done
                }
            )
            && let Some(message) = message
        {
            self.read_delivery_claim(task, &located.team, message).await?;
        }
        if located.role == Role::Reviewer {
            let submitted = held == plan::PlanHeld::No
                && matches!(
                    end,
                    RunEnd::Reported {
                        outcome: RunOutcome::Done
                    }
                );
            if submitted {
                self.review_ended(task, located, message).await?;
            }
            let cause = if submitted {
                CheckpointCause::ReviewSubmitted
            } else {
                CheckpointCause::RunEnded
            };
            self.job_ended(task, cause).await;
        }
        if located.role == Role::Security {
            let submitted = held == plan::PlanHeld::No
                && matches!(
                    end,
                    RunEnd::Reported {
                        outcome: RunOutcome::Done
                    }
                );
            if submitted {
                self.security_ended(task, located, message).await?;
            }
            let cause = if submitted {
                CheckpointCause::ReviewSubmitted
            } else {
                CheckpointCause::RunEnded
            };
            self.job_ended(task, cause).await;
        }
        if located.role == Role::Investigator {
            return match cause.filter(|cause| *cause != StopCause::Human) {
                Some(cause) => {
                    self.investigation_ended_with_cause(task, located, end, message, Some(cause))
                        .await
                }
                None => self.investigation_ended(task, located, end, message).await,
            };
        }
        self.retry_unanswered_opinion(task, located, end).await?;
        self.settle_share_answers(task, located, message).await?;
        if held == plan::PlanHeld::Yes {
            // The run said DONE but goes back for its plan, or waits for the human: nobody is told it is done.
            self.look_at(&located.team);
            return Ok(());
        }
        let tip = if self.would_queue_member_finished(task, located, end, message)? {
            self.member_branch_tip(task, located).await
        } else {
            None
        };
        self.after_run_with_tip(task, located, end, message, tip)
    }

    /// Sends the answer of investigation `inv`, given by the investigator `located` runs, to the agent that holds the task
    /// that requested it now, and notes the message for that task when it is a solo task, which the bus cannot wake.
    ///
    /// # Errors
    /// [`OwnerError`] when the text cannot be rendered or the bus refuses the message.
    async fn send_investigation_answer(
        &mut self,
        inv: &agent_runtime::agentbus::Investigation,
        located: &Located,
        answer: &str,
    ) -> Result<(), OwnerError> {
        let from: AgentName = located.agent.parse()?;
        let to = Recipient::Task {
            agent: self.holder_or(&inv.from_task, &inv.from_agent)?,
            task: inv.from_task.clone(),
        };
        let values = Variables::new()
            .with("investigation_id", inv.id.to_string())?
            .with("investigator", located.agent.as_str())?
            .with("file", inv.file.display().to_string())?
            .with("answer", answer)?;
        let text = self.parts.team_texts.render(TeamPrompt::InvestigationAnswer, &values)?;
        self.parts
            .bus
            .send(&from, &to, &Outgoing::Chat { text })
            .await
            .map_err(|source| OwnerError::Bus { source })?;
        self.note_message_to(&inv.from_task);
        Ok(())
    }

    /// Handles the end of an investigator run: records the answer, updates bus status, sends message to requester.
    async fn investigation_ended(
        &mut self,
        task: &TaskId,
        located: &Located,
        end: &RunEnd,
        message: Option<&str>,
    ) -> Result<(), OwnerError> {
        self.investigation_ended_with_cause(task, located, end, message, None)
            .await
    }

    /// Retains the harness cause when reporting an investigator's stopped run.
    async fn investigation_ended_with_cause(
        &mut self,
        task: &TaskId,
        located: &Located,
        end: &RunEnd,
        message: Option<&str>,
        cause: Option<StopCause>,
    ) -> Result<(), OwnerError> {
        let open = self
            .parts
            .bus
            .inv_open()
            .await
            .map_err(|source| OwnerError::Bus { source })?;
        let Some(inv) = open.into_iter().find(|i| i.inv_task.as_ref() == Some(task)) else {
            return Ok(());
        };
        if !self.is_investigation_requester_live(&inv.from_task) {
            return self.fail_investigation(&inv, "the requester's task ended", None).await;
        }
        if matches!(
            end,
            RunEnd::Reported {
                outcome: RunOutcome::Done
            }
        ) {
            let answer = message.unwrap_or_default();
            let has_unfinished = self.parts.state.team(&located.team).is_some_and(|team| {
                team.investigations()
                    .iter()
                    .any(|record| record.id == inv.id && !record.failed_with.is_empty())
            });
            let mut file = tokio::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .append(has_unfinished)
                .truncate(!has_unfinished)
                .open(&inv.file)
                .await
                .map_err(|source| OwnerError::WriteRecord {
                    path: inv.file.clone(),
                    source,
                })?;
            tokio::io::AsyncWriteExt::write_all(&mut file, answer.as_bytes())
                .await
                .map_err(|source| OwnerError::WriteRecord {
                    path: inv.file.clone(),
                    source,
                })?;
            file.sync_all().await.map_err(|source| OwnerError::WriteRecord {
                path: inv.file.clone(),
                source,
            })?;
            let summary: String = answer
                .lines()
                .map(str::trim)
                .find(|line| !line.is_empty())
                .unwrap_or("")
                .chars()
                .take(200)
                .collect();
            self.parts
                .bus
                .inv_set(inv.id, &InvTransition::Done { summary })
                .await
                .map_err(|source| OwnerError::Bus { source })?;
            if let Some(team) = self.automatic_conflict_team(&inv) {
                self.job_ended(task, CheckpointCause::InvestigationAnswered).await;
                self.look_at(&team);
                return Ok(());
            }
            let delivered = match self.send_investigation_answer(&inv, located, answer).await {
                Ok(()) => true,
                Err(OwnerError::Bus { source }) if investigation_delivery::is_refusal(&source) => {
                    self.defer_investigation_delivery(
                        &inv,
                        located,
                        agent_core::state::DeliveryNotice::Answer { file: inv.file.clone() },
                        &source,
                    )
                    .await?;
                    false
                }
                Err(error) => return Err(error),
            };
            self.job_ended(task, CheckpointCause::InvestigationAnswered).await;
            if delivered {
                tracing::info!(
                    event = LogEvent::InvestigationAnswered.as_str(),
                    team = %located.team,
                    id = %inv.id,
                    investigator = %located.agent,
                    chars = answer.chars().count(),
                );
            }
        } else if let Some(team) = self.automatic_conflict_team(&inv) {
            self.job_ended(task, CheckpointCause::RunEnded).await;
            self.fail_investigation(&inv, "the conflict investigator's run failed", Some(located))
                .await?;
            self.look_at(&team);
        } else {
            self.job_ended(task, CheckpointCause::RunEnded).await;
            self.requeue_investigation(&inv, located, end, message, cause).await?;
        }
        self.look_at(&located.team);
        Ok(())
    }

    /// Replaces a failed opinion while preserving ordinary task settlement.
    async fn retry_unanswered_opinion(
        &mut self,
        task: &TaskId,
        located: &Located,
        end: &RunEnd,
    ) -> Result<(), OwnerError> {
        if !matches!(
            end,
            RunEnd::Reported {
                outcome: RunOutcome::Done
            }
        ) && let Some(pulls) = self.pulls.clone()
        {
            let failure = match end {
                RunEnd::NoStatus { .. } => agent_core::state::OpinionFailure::NoStatus,
                RunEnd::Hung => agent_core::state::OpinionFailure::Silent,
                RunEnd::Reported { .. }
                | RunEnd::QuotaExhausted { .. }
                | RunEnd::RateLimited
                | RunEnd::TurnLimit
                | RunEnd::Stopped => agent_core::state::OpinionFailure::Failed,
            };
            self.retry_opinion(&pulls, &located.team, task, failure).await?;
        }
        Ok(())
    }

    /// Builds the `tracing::Span` for settling the current run of `task` in `team`.
    fn settle_span_of(&self, task: &TaskId, team: &TeamId) -> tracing::Span {
        let (run_id, run_rounds) = self
            .parts
            .state
            .find_task(task)
            .and_then(|found| found.member.current_run())
            .map_or_else(
                || (String::new(), String::new()),
                |current| {
                    let rounds_str = current
                        .rounds()
                        .iter()
                        .map(RoundId::as_str)
                        .collect::<Vec<_>>()
                        .join(",");
                    (current.id().as_str().to_owned(), rounds_str)
                },
            );
        tracing::error_span!(
            "run_settle",
            team = %team,
            rounds = %run_rounds,
            task = %task,
            run = %run_id
        )
    }

    /// The status a run's end sends its task to, and what the human is told of it.
    async fn settled_status(
        &mut self,
        ended: Ended<'_>,
        events: &mut Vec<EventKind>,
    ) -> Result<(TaskStatus, Option<Notice>), OwnerError> {
        let Ended {
            task,
            located,
            now,
            settled,
            progress,
            end,
            used_tool,
        } = ended;
        if located.role == Role::Investigator {
            self.hangs.remove(task);
            let status = if matches!(
                end,
                RunEnd::Reported {
                    outcome: RunOutcome::Done
                }
            ) {
                TaskStatus::Done
            } else {
                TaskStatus::Failed
            };
            return Ok((status, None));
        }
        // The troubles of the ladder: a task whose last step went bad with one may be asked about instead of failing.
        let trouble = match settled {
            Settled::NoStatus { .. } => Some(Trouble::NoStatus),
            Settled::Hung => Some(Trouble::Hang),
            Settled::TurnLimit => Some(Trouble::TurnLimit),
            Settled::Status(_) | Settled::Failed(_) | Settled::Questions | Settled::Paused(_) => None,
        };
        // A run whose hosted bus works again forgets the failure it was told of, whatever it did: a later failure of the
        // bus is told once more.
        if !super::bus_host::failed_in_run(&self.bus_host_failures, task) {
            self.bus_notices_told.remove(task);
        }
        let refusal_handled = self.keep_refusal(task, located, &settled, &end, now)?;
        let next = match settled {
            Settled::Status(status) => {
                self.hangs.remove(task);
                let notice = if used_tool {
                    None
                } else {
                    self.bus_not_started_notice(task, &end)
                };
                (status, notice)
            }
            Settled::NoStatus { exit_code } => {
                self.hangs.remove(task);
                self.no_status(task, located.role, exit_code)?
            }
            Settled::Failed(notice) => {
                self.hangs.remove(task);
                self.settle_failed_without_tool(task, &end, used_tool, now, notice)?
            }
            Settled::Questions => {
                self.hangs.remove(task);
                let origin = self.questions_origin(task).await?;
                match self.ask(task, located, now, events, origin).await? {
                    Asked::Recorded(notice) => (TaskStatus::Questions, notice),
                    Asked::Unusable { number, detail, notice } => {
                        self.unusable_questions(task, number, detail, notice)?
                    }
                }
            }
            Settled::Paused(pause) => {
                self.hangs.remove(task);
                if let Some(handled) = refusal_handled {
                    // The refusal was handled by a change of agent or a wait for a free one.
                    (handled.status, Some(handled.notice))
                } else {
                    match self.pause_account(task, located, &end, now).await? {
                        accounts::AccountHandled::Paused { until, notice } => {
                            self.wakes.insert(task.clone(), until);
                            (TaskStatus::Paused, notice)
                        }
                        accounts::AccountHandled::NotAnAccount => {
                            self.wakes.insert(task.clone(), pause.until);
                            let notice = Notice::Paused {
                                until: pause.until,
                                reason: pause.reason,
                                kind: pause.kind,
                                evidence: pause.evidence,
                            };
                            (TaskStatus::Paused, Some(notice))
                        }
                    }
                }
            }
            Settled::Hung => self.hung(task, located.role, progress)?,
            Settled::TurnLimit => {
                self.hangs.remove(task);
                self.turn_limit(task)?
            }
        };
        if next.0 == TaskStatus::Failed
            && let Some(trouble) = trouble
            && let Some(asked) = self.ask_after_last_step(task, located, trouble, now, events).await?
        {
            return Ok(asked);
        }
        Ok(next)
    }

    /// Keeps what a run's end says about the provider's refusals. A refused run counts one more refusal in a row for its
    /// task and keeps its agent out of new work until the pause ends; any other end clears the count. When the rule says
    /// to change the agent, the task is taken over by the agent [`agent_core::decide::replacement::refused::pick`] chooses, or kept paused until
    /// one is free; the caller replaces the normal pause notice with the returned one.
    ///
    /// Returns `Some` with the new status and notice when the refusal was handled by a change of agent or a wait for a
    /// free one; `None` when the normal pause is what follows.
    fn keep_refusal(
        &mut self,
        task: &TaskId,
        located: &Located,
        settled: &Settled,
        end: &RunEnd,
        now: Timestamp,
    ) -> Result<Option<RefusalHandled>, OwnerError> {
        let refused = match (settled, limit_of(end, now)) {
            (Settled::Paused(pause), Some(limit)) => Some((pause, limit)),
            _ => None,
        };
        let Some((pause, limit)) = refused else {
            self.parts.state.record_limit_refusals(task.clone(), 0);
            return Ok(None);
        };
        let refusals = next_refusals(self.parts.state.limit_refusals(task), end);
        let answer = decide(&self.refusal_facts(limit, refusals));
        self.parts.state.record_limit_refusals(task.clone(), refusals);
        let agent: AgentName = located.agent.parse()?;
        let return_at = match end {
            RunEnd::QuotaExhausted { resets_at: Some(reset) } => (*reset).max(pause.until),
            RunEnd::QuotaExhausted { resets_at: None }
            | RunEnd::RateLimited
            | RunEnd::Reported { .. }
            | RunEnd::NoStatus { .. }
            | RunEnd::Hung
            | RunEnd::TurnLimit
            | RunEnd::Stopped => pause.until,
        };
        self.parts.state.keep_refused_until(agent.clone(), return_at);
        let decision = match answer {
            Decision::Pause => "pause",
            Decision::ChangeAgent => "change_agent",
        };
        tracing::debug!(
            event = LogEvent::DecisionTaken.as_str(),
            team = %located.team,
            task = %task,
            decision = "limit",
            agent = %located.agent,
            refusals = refusals,
            result = decision,
            return_at = %return_at,
            "a run refused by its provider is counted and the rule answers it"
        );
        if answer == Decision::ChangeAgent && located.role != Role::Reviewer {
            return self.handle_change_agent(task, located, &agent, pause.until, now);
        }
        Ok(None)
    }

    /// Candidates retain the configured tier, provider and remaining run capacity.
    fn refusal_candidates<'a>(
        &'a self,
        names: &'a [AgentName],
        holder_tier: Tier,
        going: &[Going],
        now: Timestamp,
    ) -> Vec<agent_core::decide::replacement::refused::Candidate<'a>> {
        use agent_core::decide::replacement::refused::Candidate;
        // An agent of a paused account takes nothing over, whatever its provider says.
        let free = self.not_of_paused_accounts(names, now);
        names
            .iter()
            .filter(|name| free.contains(name))
            .filter_map(|name| {
                let tier = self.tier_of(name)?;
                if tier < holder_tier {
                    return None;
                }
                Some(Candidate {
                    name,
                    provider: self.refusal_provider(name)?,
                    tier,
                    busy: busy_run(name, limit_for(self.parts.settings.config.limits(), tier), going).is_some(),
                    refused_until: self.parts.state.refused_until(name),
                })
            })
            .collect()
    }

    /// Both ordinary agents and investigators have provider identities.
    fn refusal_provider(&self, name: &AgentName) -> Option<&str> {
        use agent_core::decide::pool::provider_of;
        let config = &self.parts.settings.config;
        config
            .agent(name)
            .map(|agent| provider_of(agent.cli, agent.model.as_ref()))
            .or_else(|| {
                config
                    .investigators()
                    .iter()
                    .find(|(key, _)| key.as_str() == name.as_str())
                    .map(|(_, agent)| provider_of(agent.cli, agent.model.as_ref()))
            })
    }

    /// Uses the refusal selection rules, then takes over or waits for capacity.
    fn handle_change_agent(
        &mut self,
        task: &TaskId,
        located: &Located,
        agent: &AgentName,
        until: Timestamp,
        now: Timestamp,
    ) -> Result<Option<RefusalHandled>, OwnerError> {
        let return_at = self.parts.state.refused_until(agent).unwrap_or(until);
        match self.pick_refusal_replacement(task, located, agent, now)? {
            held_handover::RefusalPick::Agent {
                new_agent,
                refused_provider,
            } => {
                self.hand_over_refused_task(task, &new_agent, located, agent, return_at, now)?;
                Ok(Some(RefusalHandled {
                    status: TaskStatus::Queued,
                    notice: Notice::AgentChanged {
                        refused_agent: agent.clone(),
                        refused_provider,
                        return_at,
                        new_agent,
                    },
                }))
            }
            held_handover::RefusalPick::NoneFree {
                earliest_return,
                refused_provider,
            } => {
                let until = earliest_return.map_or(until, |at| at.min(until));
                let first_wait = !self.wakes.contains_key(task);
                // Set the wake so the task is picked up when a candidate returns.
                self.wakes.insert(task.clone(), until);
                if first_wait {
                    tracing::info!(
                        event = LogEvent::TaskWaitForFreeAgent.as_str(),
                        team = %located.team,
                        task = %task,
                        agent = located.agent,
                        refused_provider = %refused_provider,
                        return_at = %return_at,
                        "no agent is free to take over a task whose agent was refused by its provider"
                    );
                }
                Ok(Some(RefusalHandled {
                    status: TaskStatus::Paused,
                    notice: Notice::NoFreeAgent {
                        refused_agent: agent.clone(),
                        refused_provider,
                        return_at,
                    },
                }))
            }
        }
    }

    /// Hands a refused task over to `new_agent`: the existing takeover mechanism, with the briefing of a takeover.
    fn hand_over_refused_task(
        &mut self,
        task: &TaskId,
        new_agent: &AgentName,
        located: &Located,
        refused_agent: &AgentName,
        return_at: Timestamp,
        now: Timestamp,
    ) -> Result<(), OwnerError> {
        let held = self
            .participant_of(refused_agent)
            .ok_or_else(|| OwnerError::LostTask { task: task.clone() })?;
        self.hand_task_over(
            task,
            new_agent,
            &held,
            agent_core::state::Choice::Harness,
            Trouble::NoStatus,
            now,
        )?;
        log_decision(
            "takeover",
            &format!("task={task}, from={}", held.name()),
            &format!("agent={new_agent}"),
        );
        tracing::info!(
            event = LogEvent::TaskAgentChanged.as_str(),
            team = %located.team,
            task = %task,
            refused_agent = refused_agent.as_str(),
            new_agent = new_agent.as_str(),
            refused_provider = self.refusal_provider(refused_agent).unwrap_or(refused_agent.as_str()),
            return_at = %return_at,
            "a task whose agent was refused by its provider was handed over to a free agent"
        );
        Ok(())
    }

    /// The facts of a refusal that showed `limit`, the `refusals`-th in a row of its task, with the configured retries and
    /// the longest wait for a named reset.
    pub(super) fn refusal_facts(&self, limit: Limit, refusals: u32) -> Refusal {
        // The retries and the longest wait are machine-wide: every repository's accounts pause and wait one way.
        let replacement = self.parts.settings.config.replacement();
        Refusal {
            limit,
            refusals,
            retries: replacement.limit_retries().get(),
            wait_limit: time::Duration::minutes(i64::from(replacement.limit_wait_minutes())),
        }
    }

    /// The notice a run that ended on a status other than DONE, without a tool call, gets when its hosted bus never
    /// started: the human is told the bus is the cause, as for a failed run. `end` is the reported end, which carries
    /// the status; a status always comes from a reported end, so any other end gets no notice.
    fn bus_not_started_notice(&mut self, task: &TaskId, end: &RunEnd) -> Option<Notice> {
        if !super::bus_host::failed_in_run(&self.bus_host_failures, task) {
            return None;
        }
        let RunEnd::Reported { outcome } = end else {
            return None;
        };
        // A DONE run is not told that it did no work: the notice says the run did no work with its bus.
        if *outcome == agent_core::status::RunOutcome::Done {
            return None;
        }
        // The same bus failure is told once: the human was told at the first sleeping end.
        if !self.bus_notices_told.insert(task.clone()) {
            return None;
        }
        Some(Notice::BusNotStarted {
            message: format!("STATUS: {}", outcome.as_str()),
        })
    }

    /// What the run of `task` that failed does with its task, at `at`: a run that reported `STATUS: FAILED`, called no
    /// tool step, opened its session, and was not already retried for a failed run without a tool call is sent to a new
    /// session (queued, nobody told); any other failed run fails the task and the human is told, as before. `end` is the
    /// run's real end as the classifier reported it, so a failure that did not report `STATUS: FAILED` is never retried.
    fn settle_failed_without_tool(
        &mut self,
        task: &TaskId,
        end: &RunEnd,
        used_tool: bool,
        at: Timestamp,
        notice: Notice,
    ) -> Result<(TaskStatus, Option<Notice>), OwnerError> {
        // A FAILED a member, a soloist or a coordinator reports after it used a tool is its own verdict on the work: the
        // ladder carries the task on.
        if matches!(
            end,
            RunEnd::Reported {
                outcome: RunOutcome::Failed
            }
        ) && used_tool
        {
            let role = self.locate(task)?.role;
            // A member, a soloist and a coordinator take the same ladder: a new session, another agent, and the human
            // last. A lead that fails in a merge conflict pass keeps the escalation of that pass (its passes, the
            // investigator, then the human), so it falls through here as before; a worker, a reviewer and an
            // investigator end failed.
            let takes_the_ladder = match role {
                Role::Member => true,
                Role::Solo | Role::Coordinator => !self.merge_conflict_under_way(task)?,
                Role::Worker | Role::Reviewer | Role::Investigator | Role::Security => false,
            };
            if takes_the_ladder {
                return self.after_declared_failure(task, role, notice);
            }
        }
        let (first_of_session, already_retried) = match self.parts.state.find_task(task) {
            Some(found) => {
                let first = found.member.first_of_session();
                let already = found
                    .member
                    .renewals()
                    .is_some_and(|renewals| renewals.reason() == Trouble::NoToolCall)
                    && found.member.is_the_renewed_run();
                (first, already)
            }
            None => (false, false),
        };
        // A run whose hosted bus never started had no tool: the retry would repeat it without one, so the human is told at
        // once, with the notice that names the bus as the cause.
        if !used_tool && super::bus_host::failed_in_run(&self.bus_host_failures, task) {
            let Notice::Failed { message } = notice else {
                return Ok((TaskStatus::Failed, Some(notice)));
            };
            return Ok((TaskStatus::Failed, Some(Notice::BusNotStarted { message })));
        }
        if after_failed_without_tool(end, used_tool, first_of_session, already_retried) == AfterFailedWithoutTool::Retry
        {
            if let Err(source) = self.parts.state.renew_task(task, Trouble::NoToolCall, at) {
                return Err(source.into());
            }
            let context = self.notice_context(task, at, None)?;
            tracing::info!(
                event = LogEvent::RunNoToolRetry.as_str(),
                task = %task,
                agent = context.agent,
                cli = %context.cli.map_or_else(|| "unknown".to_owned(), |cli| cli.to_string()),
                model = context.model.unwrap_or("default"),
                "first failed run without a tool call queued in a new session",
            );
            Ok((TaskStatus::Queued, None))
        } else if already_retried
            && first_of_session
            && matches!(
                end,
                RunEnd::Reported {
                    outcome: RunOutcome::Failed
                }
            )
            && !used_tool
        {
            // A second run that reported FAILED without calling a tool has used the one retry: the human is told the
            // named reason — the CLI or the model did not offer or use the tools — beside what the run said last. The
            // reason is drawn only from a reported failure; any other notice is told as itself.
            let Notice::Failed { message } = notice else {
                return Ok((TaskStatus::Failed, Some(notice)));
            };
            let context = self.notice_context(task, at, None)?;
            tracing::warn!(
                event = LogEvent::RunNoToolFailed.as_str(),
                task = %task,
                agent = context.agent,
                cli = %context.cli.map_or_else(|| "unknown".to_owned(), |cli| cli.to_string()),
                model = context.model.unwrap_or("default"),
                "two runs failed without a tool call; check this agent's CLI and model configuration",
            );
            Ok((TaskStatus::Failed, Some(Notice::FailedNoTool { message })))
        } else {
            Ok((TaskStatus::Failed, Some(notice)))
        }
    }

    /// Whether the team of the lead `task` has a merge conflict pass under way on one of its items: the lead's runs
    /// belong to that pass then, and its failure is the conflict path's to settle.
    ///
    /// # Errors
    /// [`OwnerError::LostTask`] when the task is not in the state.
    fn merge_conflict_under_way(&self, task: &TaskId) -> Result<bool, OwnerError> {
        let found = self
            .parts
            .state
            .find_task(task)
            .ok_or_else(|| OwnerError::LostTask { task: task.clone() })?;
        Ok(found.team.items().iter().any(|item| item.merge_conflict().is_some()))
    }

    /// What follows a run of `task` that reported `STATUS: FAILED` after it used a tool: a new session once, then another
    /// agent (a member's work may go to its lead), and the human, told with `notice`, only when the ladder has no rung
    /// left. A member, a soloist and a coordinator take the same steps.
    ///
    /// # Errors
    /// [`OwnerError`] when the task is gone or the ladder cannot record its step.
    fn after_declared_failure(
        &mut self,
        task: &TaskId,
        role: Role,
        notice: Notice,
    ) -> Result<(TaskStatus, Option<Notice>), OwnerError> {
        // `[replacement] mode = "off"` of the task's repository: the task fails and the human decides, as before the
        // ladder took declared failures.
        if self.replacement_of_task(task)?.mode() == ReplacementMode::Off {
            return Ok((TaskStatus::Failed, Some(notice)));
        }
        let count = self
            .parts
            .state
            .find_task(task)
            .ok_or_else(|| OwnerError::LostTask { task: task.clone() })?
            .member
            .bad_runs_since_renewal();
        Ok(match self.climb(task, role, Trouble::Failed, count)? {
            // A declared failure is never resumed in its session, so SameSession does not come from the ladder for it.
            Step::SameSession | Step::NewSession | Step::HandedOver => (TaskStatus::Queued, None),
            Step::ToLead => (TaskStatus::Stopped, None),
            Step::Waits => (TaskStatus::Paused, None),
            Step::Failed => (TaskStatus::Failed, Some(notice)),
        })
    }

    /// Decide continuation from the persisted suffix of the session, so a restart never resets its budget: the same
    /// session up to `turn_limit_resumes` times, then the ladder's new session, then the human.
    fn turn_limit(&mut self, task: &TaskId) -> Result<(TaskStatus, Option<Notice>), OwnerError> {
        let role = self.locate(task)?.role;
        let found = self
            .parts
            .state
            .find_task(task)
            .ok_or_else(|| OwnerError::LostTask { task: task.clone() })?;
        let count = consecutive_turn_limits(found.member.session_runs());
        let session = found.member.runs().last().and_then(|run| run.session());
        let limits = self.parts.settings.config_for(found.team.repo()).limits();
        let limit = limits.turn_limit_resumes;
        let next = match after_turn_limit(count, session, limits) {
            AfterTurnLimit::Resume => (TaskStatus::Queued, None),
            // After the resumes of its session the task goes up the ladder: a new session, or the human.
            AfterTurnLimit::Exhausted => {
                match self.climb(task, role, Trouble::TurnLimit, u32::try_from(count).unwrap_or(u32::MAX))? {
                    Step::SameSession | Step::NewSession | Step::HandedOver => (TaskStatus::Queued, None),
                    Step::ToLead => (TaskStatus::Stopped, None),
                    Step::Waits => (TaskStatus::Paused, None),
                    Step::Failed => (TaskStatus::Failed, Some(Notice::TurnLimitExhausted { count, limit })),
                }
            }
            AfterTurnLimit::NoSession => (TaskStatus::Failed, Some(Notice::TurnLimitNoSession)),
        };
        Ok(next)
    }

    /// What follows a run that ended without a STATUS: line: it is resumed up to twice in a row, then started in a new
    /// session, or fails when the ladder has no step left.
    fn no_status(
        &mut self,
        task: &TaskId,
        role: Role,
        exit: Option<i32>,
    ) -> Result<(TaskStatus, Option<Notice>), OwnerError> {
        let count = self
            .parts
            .state
            .find_task(task)
            .ok_or_else(|| OwnerError::LostTask { task: task.clone() })?
            .member
            .bad_runs_since_renewal();
        let next = match self.climb(task, role, Trouble::NoStatus, count)? {
            Step::SameSession => {
                self.reasons.insert(task.clone(), Why::NoStatus);
                (TaskStatus::Queued, None)
            }
            Step::NewSession | Step::HandedOver => (TaskStatus::Queued, None),
            Step::ToLead => (TaskStatus::Stopped, None),
            Step::Waits => (TaskStatus::Paused, None),
            Step::Failed => (TaskStatus::Failed, Some(Notice::NoStatus { exit })),
        };
        Ok(next)
    }

    /// What follows a hung run: it is resumed, after the last strike started in a new session, and when the ladder has
    /// no step left the task fails and the human is told.
    fn hung(
        &mut self,
        task: &TaskId,
        role: Role,
        progress: Progress,
    ) -> Result<(TaskStatus, Option<Notice>), OwnerError> {
        let watchdog = self.parts.settings.config.watchdog();
        // A run that did something before it went silent starts the count again.
        let count = match progress {
            Progress::Made => 1,
            Progress::Nothing => self.hangs.get(task).copied().unwrap_or(0).saturating_add(1),
        };
        self.hangs.insert(task.clone(), count);
        let notice = Notice::Hung {
            minutes: watchdog.hang_minutes.as_duration().as_secs() / SECS_PER_MINUTE,
            strikes: watchdog.hang_strikes.get(),
        };
        let next = match self.climb(task, role, Trouble::Hang, count)? {
            Step::SameSession => (TaskStatus::Queued, None),
            Step::NewSession | Step::HandedOver => {
                self.hangs.remove(task);
                (TaskStatus::Queued, None)
            }
            Step::ToLead => {
                self.hangs.remove(task);
                (TaskStatus::Stopped, None)
            }
            Step::Waits => {
                self.hangs.remove(task);
                (TaskStatus::Paused, None)
            }
            Step::Failed => {
                self.hangs.remove(task);
                (TaskStatus::Failed, Some(notice))
            }
        };
        Ok(next)
    }

    /// Begins a new session of `task`, whose run the daemon's own stop just cut, when `[restart] session` and the cut say
    /// so: its next run is briefed with the reason `daemon_down`, and no retry is counted for it. The stop is the proof
    /// that the daemon cut the run: an earlier end with no exit code may be a signal's.
    ///
    /// # Errors
    /// [`OwnerError`] when the task is gone or the state refuses the new session.
    fn begin_session_after_stop(&mut self, task: &TaskId, located: &Located) -> Result<(), OwnerError> {
        let setting = self.parts.state.find_task(task).map_or_else(
            || self.parts.settings.config.restart().session,
            |found| self.parts.settings.config_for(found.team.repo()).restart().session,
        );
        let round = open_round_of(&self.parts.state, task);
        let begins = self
            .parts
            .state
            .find_task(task)
            .ok_or_else(|| OwnerError::LostTask { task: task.clone() })?
            .member;
        if after_cut(setting, located.role, begins, round.as_ref()) == AfterCut::NewSession {
            let at = self.after_last_run(task)?;
            self.parts.state.begin_holder_session(task, Trouble::DaemonDown, at)?;
            log_decision("restart", &task.as_str(), &"NewSession");
        }
        Ok(())
    }

    /// The ladder's step for `task`, which a restart or a stop of the daemon left with the no-status retries of its
    /// session used up: a new session, another agent or the lead; a renewal or a hand-over is recorded when it is one.
    fn restart_anew(&mut self, task: &TaskId, located: &Located) -> Result<Step, OwnerError> {
        let count = self
            .parts
            .state
            .find_task(task)
            .ok_or_else(|| OwnerError::LostTask { task: task.clone() })?
            .member
            .bad_runs_since_renewal();
        self.climb(task, located.role, Trouble::NoStatus, count)
    }

    /// The ladder's step for `task` of `role`, whose last `count` runs in a row went bad with `trouble`; with no step
    /// left, who takes it over under `[replacement]`. A new session and a hand-over are recorded in the state at once, so
    /// that a restart before the next run begins keeps them.
    fn climb(&mut self, task: &TaskId, role: Role, trouble: Trouble, count: u32) -> Result<Step, OwnerError> {
        let config = &self.parts.settings.config;
        let found = self
            .parts
            .state
            .find_task(task)
            .ok_or_else(|| OwnerError::LostTask { task: task.clone() })?;
        let member = found.member;
        let limits = self.parts.settings.config_for(found.team.repo()).limits();
        let renewals = Renewals {
            used: member.renewals().map_or(0, agent_core::state::Renewals::used),
            // The budget belongs to the repository the task works for: its rules file holds its own new sessions.
            allowed: self.replacement_of_task(task)?.new_sessions().get(),
        };
        let step = next_step(
            role,
            trouble,
            count,
            member.last_session(),
            renewals,
            config.watchdog(),
            limits,
        );
        let renewed = match step {
            LadderStep::SameSession => Some(Step::SameSession),
            LadderStep::NewSession => {
                let at = self.after_last_run(task)?;
                let renewed_now = self
                    .parts
                    .state
                    .renew_task(task, trouble, at)?
                    .then_some(Step::NewSession);
                if renewed_now.is_some() {
                    self.queue_for_task(task, CheckpointCause::HolderChanged);
                }
                renewed_now
            }
            LadderStep::GiveUp => None,
        };
        // With no step left — a task with no run to have gone bad has none either — another agent or the lead may take
        // it over.
        let step = match renewed {
            Some(step) => step,
            None => match self.take_over(task, role, trouble)? {
                takeover::Takeover::Agent => Step::HandedOver,
                takeover::Takeover::Lead => Step::ToLead,
                takeover::Takeover::Wait => Step::Waits,
                takeover::Takeover::Nobody => Step::Failed,
            },
        };
        log_decision(
            "ladder",
            &format!(
                "trouble={trouble:?}, count={count}, role={role:?}, new_sessions_used={}, new_sessions={}",
                renewals.used, renewals.allowed
            ),
            &format!("{step:?}"),
        );
        Ok(step)
    }

    /// The time to record a new session or a hand-over of `task` at: now, and never before its last run started.
    fn after_last_run(&self, task: &TaskId) -> Result<Timestamp, OwnerError> {
        let now = Timestamp::now(&self.parts.clock)?;
        let member = self
            .parts
            .state
            .find_task(task)
            .ok_or_else(|| OwnerError::LostTask { task: task.clone() })?
            .member;
        // A clock set back during the run is not before its start: the run's end is clamped the same way.
        Ok(member
            .runs()
            .last()
            .map(agent_core::state::Run::started_at)
            .filter(|started| started.as_utc() > now.as_utc())
            .unwrap_or(now))
    }

    /// Logs that the run that ended with `number` wrote answers in its own questions file: they are not taken.
    ///
    /// # Errors
    /// [`OwnerError::LostTask`] when the task has no run to name.
    fn log_run_self_answer(&self, task: &TaskId, number: NonZeroU32) -> Result<(), OwnerError> {
        let lost = || OwnerError::LostTask { task: task.clone() };
        let run = self
            .parts
            .state
            .find_task(task)
            .ok_or_else(lost)?
            .member
            .runs()
            .last()
            .map(|run| run.id().clone())
            .ok_or_else(lost)?;
        tracing::warn!(
            event = LogEvent::QuestionsSelfAnswered.as_str(),
            task = %task,
            run = %run,
            number = %number,
            "the run wrote answers in its questions file: they are not taken, the human answers the copy"
        );
        Ok(())
    }

    /// Publishes and sets aside run questions, or adds instructions to unanswered harness questions.
    ///
    /// # Errors
    /// The reason, as text, when the copy or the instructions cannot be written.
    async fn copy_questions(
        &self,
        task: &TaskId,
        number: NonZeroU32,
        origin: QuestionOrigin,
        loaded: &questions::Loaded,
        path: &std::path::Path,
    ) -> Result<(), String> {
        if origin == QuestionOrigin::Run {
            let text = question_files::human_copy(&loaded.text, &self.parts.question_texts, task)
                .map_err(|problem| error_chain(&problem))?;
            question_files::take_run_file(self.parts.store.home(), task, number, &text, loaded.mode)
                .await
                .map_err(|problem| error_chain(&problem))?;
            // The run's own file is set aside: its questions are the records' copy from now on.
            if let Err(problem) = question_files::set_aside_run_file(self.parts.store.home(), task, number).await {
                tracing::warn!(
                    event = LogEvent::QuestionsFileInvalid.as_str(),
                    task = %task,
                    error = %error_chain(&problem),
                    "the run's questions file cannot be set aside: the copy in the records is the question"
                );
            }
        } else if !loaded.file.is_answered() {
            // The harness wrote this question into the records itself: the copy gets the daemon's instructions.
            let prepared = question_files::harness_copy(&loaded.file, &self.parts.question_texts, task)
                .map_err(|problem| error_chain(&problem))?;
            agent_runtime::text_file::replace_text_file(path, &prepared, loaded.mode)
                .await
                .map_err(|problem| error_chain(&problem))?;
        }
        Ok(())
    }

    /// Uses the protected asked marker to identify harness questions; a missing run source stays a run question.
    ///
    /// # Errors
    /// [`OwnerError::QuestionNumbers`] when the task has no number left for its questions.
    async fn questions_origin(&mut self, task: &TaskId) -> Result<QuestionOrigin, OwnerError> {
        let number =
            next_number(&self.member_mut(task)?.1).ok_or_else(|| OwnerError::QuestionNumbers { task: task.clone() })?;
        let asked_file = self.parts.store.home().questions_asked_file(task, number);
        match tokio::fs::try_exists(&asked_file).await {
            Ok(true) => Ok(QuestionOrigin::Harness),
            Ok(false) => Ok(QuestionOrigin::Run),
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::QuestionsFileInvalid.as_str(),
                    task = %task,
                    path = %asked_file.display(),
                    error = %error,
                    "the asked marker cannot be looked at: the run must supply its questions"
                );
                Ok(QuestionOrigin::Run)
            }
        }
    }

    /// Records the questions the agent asked, when their file is usable.
    async fn ask(
        &mut self,
        task: &TaskId,
        located: &Located,
        now: Timestamp,
        events: &mut Vec<EventKind>,
        origin: QuestionOrigin,
    ) -> Result<Asked, OwnerError> {
        let number =
            next_number(&self.member_mut(task)?.1).ok_or_else(|| OwnerError::QuestionNumbers { task: task.clone() })?;
        // The run's own file is read once, here; the human answers its copy in the records, which the run cannot write.
        let run_path = self.parts.store.home().run_questions_file(task, number);
        let path = self.parts.store.home().questions_file(task, number);
        let unusable = |reason: String| Asked::Unusable {
            number,
            detail: reason.clone(),
            notice: Notice::QuestionsMissing {
                file: run_path.clone(),
                reason,
            },
        };
        // A bad run source must fail rather than fall back to an older publication.
        let from_run = origin == QuestionOrigin::Run;
        let source = if from_run { &run_path } else { &path };
        let loaded = match questions::read(source).await {
            Ok(loaded) => loaded,
            Err(problem) => {
                let reason = error_chain(&problem);
                tracing::warn!(
                    event = LogEvent::QuestionsFileInvalid.as_str(),
                    path = %source.display(),
                    %reason,
                    "a questions file cannot be read or is invalid"
                );
                return Ok(unusable(reason));
            }
        };
        // Judge only the run source; a harness question may already contain the human's answers.
        let self_answered = from_run && question_files::without_run_answers(&loaded.text).1;
        if self_answered {
            self.log_run_self_answer(task, number)?;
        }
        if let Err(reason) = self.copy_questions(task, number, origin, &loaded, &path).await {
            return Ok(unusable(reason));
        }
        let loaded = match questions::read(&path).await {
            Ok(loaded) => loaded,
            Err(problem) => return Ok(unusable(error_chain(&problem))),
        };
        let file = match path.to_str().map(AbsolutePath::from_str) {
            Some(Ok(file)) => file,
            Some(Err(problem)) => return Ok(unusable(error_chain(&problem))),
            None => return Ok(unusable("the path is not UTF-8 text".to_owned())),
        };
        let (_, mut member) = self.member_mut(task)?;
        member
            .ask_question(Question::new(number, file, now))
            .map_err(|source| OwnerError::Question {
                task: task.clone(),
                source,
            })?;
        events.push(EventKind::QuestionAsked {
            team: located.team.clone(),
            task: task.clone(),
            number,
        });
        if !loaded.file.is_answered() {
            self.watch_questions(task, &path);
        }
        // What the human sees is the file with the daemon's instructions in it.
        if let Some(text) = self
            .questions_text(
                now,
                &located.team,
                task,
                &path,
                agent_core::history::EventKind::QuestionAsked,
            )
            .await
        {
            self.record_event_at(
                now,
                &located.team,
                self.rounds_of_tasks(std::slice::from_ref(task)),
                HistoryEvent::QuestionAsked {
                    task: task.clone(),
                    number,
                    text,
                },
            );
        }
        let notice = (!loaded.file.is_answered()).then_some(Notice::Questions { number, file: path });
        Ok(Asked::Recorded(notice))
    }

    /// Sends back a run whose questions file could not be read when the member keeps a plan and has send-backs left
    /// under `[plan] bounces` plus what the human granted; otherwise fails the task with `notice`.
    fn unusable_questions(
        &mut self,
        task: &TaskId,
        number: NonZeroU32,
        detail: String,
        notice: Notice,
    ) -> Result<(TaskStatus, Option<Notice>), OwnerError> {
        self.release_watch(task);
        // The bounces belong to the repository the task works for: its rules file holds its own ones.
        let bounces = self.repo_config_of(&self.locate(task)?.team).plan().bounces();
        let (_, mut member) = self.member_mut(task)?;
        let can_send_back = member.plan().is_some_and(|keeping| {
            let limit = keeping.limit(bounces);
            limit > 0 && keeping.spent() < limit
        });
        if can_send_back {
            member.send_back(PlanReason::questions_unreadable(number, detail));
            Ok((TaskStatus::Queued, None))
        } else {
            Ok((TaskStatus::Failed, Some(notice)))
        }
    }

    // ---- paused tasks and shutdown --------------------------------------------------------------------------

    /// Queues the paused tasks whose time has come.
    async fn wake_due(&mut self) -> Result<(), OwnerError> {
        let now = Timestamp::now(&self.parts.clock)?;
        self.resume_accounts(now);
        if self.update_holds(now).await {
            self.save().await?;
        }
        let waiting: Vec<TaskId> = self.wakes.keys().cloned().collect();
        for task in waiting {
            if self.human_pauses.contains_key(&task) {
                self.wakes.remove(&task);
                continue;
            }
            let Some(found) = self.parts.state.find_task(&task) else {
                self.wakes.remove(&task);
                continue;
            };
            if found.member.status() != TaskStatus::Paused {
                self.wakes.remove(&task);
                self.parts.state.release_task_from_account(&task);
                continue;
            }
            let located = self.locate(&task)?;
            let agent: AgentName = located.agent.parse()?;
            let mut notice = None;
            if let Some(until) = self.parts.state.refused_until(&agent).filter(|at| *at > now)
                && let Some(agent_core::state::RunState::Ended { at, end }) =
                    found.member.runs().last().map(agent_core::state::Run::state)
                && let Some(limit) = limit_of(end, *at)
                && !matches!(located.role, Role::Reviewer | Role::Investigator | Role::Security)
                && decide(&self.refusal_facts(limit, self.parts.state.limit_refusals(&task).max(1)))
                    == Decision::ChangeAgent
                && let Some(handled) = self.handle_change_agent(&task, &located, &agent, until, now)?
            {
                if handled.status == TaskStatus::Paused {
                    continue;
                }
                notice = Some(handled.notice);
            }
            if notice.is_none() && self.wakes.get(&task).is_some_and(|at| *at > now) {
                continue;
            }
            self.wakes.remove(&task);
            self.parts.state.release_task_from_account(&task);
            let mut events = Vec::new();
            self.move_to(&task, &located.team, TaskStatus::Queued, &mut events)?;
            self.commit(&task, &located, now, events, notice).await?;
        }
        Ok(())
    }

    /// Waits for the runs, which are stopping because the shutdown is cancelled, and records how each ended.
    async fn stop_runs(&mut self) -> Result<(), OwnerError> {
        let waiting = self.parts.state.queued_order();
        let had_runs = !self.runs.is_empty();
        self.shutdown.cancel();
        while let Some(joined) = self.runs.join_next_with_id().await {
            self.settle_joined(joined).await?;
        }
        if had_runs {
            self.parts.state.place_waiting_after_interrupted(&waiting);
            self.save().await?;
        }
        Ok(())
    }

    // ---- requests -------------------------------------------------------------------------------------------

    /// Answers one message of a connection.
    ///
    /// # Errors
    /// [`OwnerError`] when a request changes the state and it cannot be saved.
    #[expect(
        clippy::too_many_lines,
        reason = "the request loop answers every request kind in one match; the proposal routing adds seven lines to it"
    )]
    async fn handle(&mut self, message: Message) -> Result<(), OwnerError> {
        let span = owner_request_span();
        Box::pin(async move {
            match message {
                Message::Request {
                    client,
                    command,
                    authority,
                    reply,
                } => {
                    let (command, authority) = match self.route_proposal(&client, command, authority).await {
                        room::voting::Routed::Answered(answer) => {
                            deliver_answer(reply, answer);
                            return Ok(());
                        }
                        room::voting::Routed::Dispatch(command, authority) => (*command, authority),
                    };
                    // A run starts when its team and its task exist, and its fetch of the base may take a while:
                    // it is handled before the rest, outside the state.
                    let command = match command {
                        Command::Run(request) => return self.run_request(request, reply).await,
                        other => other,
                    };
                    let Some((command, reply)) = self.job_command(command, reply) else {
                        return Ok(());
                    };
                    let decided_by = DecidedBy::from(&authority);
                    let answer = match command {
                        Command::Answer(request) => self
                            .answer_request(&client, request, AnswerSource::from_authority(&authority))
                            .await?
                            .map(|(reply, _split)| reply),
                        Command::Stop(request) => {
                            self.control_request(&client, Steer::Stop, &request.target, decided_by)
                                .await?
                        }
                        Command::Pause(request) => {
                            self.control_request(&client, Steer::Pause, &request.target, decided_by)
                                .await?
                        }
                        Command::Unpause(request) => {
                            self.control_request(&client, Steer::Unpause, &request.target, decided_by)
                                .await?
                        }
                        Command::Resume(request) => self.resume_request(&client, &request.target, decided_by).await?,
                        Command::Renew(request) => self.renew_request(&client, request, decided_by).await?,
                        Command::Say(request) => self.say_request(&client, request, decided_by).await?,
                        Command::Room(request) => self.authorized_room_request(&client, request, &authority).await?,
                        Command::Remove(req) => return self.remove_deferred(&client, req, decided_by, reply).await,
                        Command::Swap(request) => self.swap_request(&client, request, decided_by).await?,
                        Command::Add(request) => self.add_request(request, decided_by).await?,
                        Command::Accept(request) => self.accept_reply(request, decided_by).await?,
                        Command::Unhold(request) => self.unhold_request(request).await?,
                        Command::Notify(request) => self.notify_command(request, decided_by)?,
                        Command::DrainForRestart { lease_seconds } => Ok(self.drain_for_restart(lease_seconds)?),
                        other => self.answer(&other).await,
                    };
                    deliver_answer(reply, answer);
                }
                Message::Answer {
                    client,
                    request,
                    authority,
                    reply,
                } => {
                    let answer = self
                        .answer_request(&client, request, AnswerSource::from_authority(&authority))
                        .await?;
                    if let Err(ref failure) = answer {
                        tracing::warn!(event = LogEvent::RequestRefused.as_str(),
                            kind = ?failure.kind, reason = %failure.message, "an answer request was refused");
                    }
                    if reply.send(answer).is_err() {
                        // The connection closed while the answer was being recorded: there is nobody left to notify.
                        tracing::debug!(event = LogEvent::PeerGone.as_str(), "the answer connection closed");
                    }
                }
                Message::Stop {
                    client,
                    request,
                    authority,
                    reply,
                } => {
                    let answer = self.stop_request(&client, request, DecidedBy::from(&authority)).await?;
                    if let Err(ref failure) = answer {
                        tracing::warn!(event = LogEvent::RequestRefused.as_str(),
                            kind = ?failure.kind, reason = %failure.message, "a stop request was refused");
                    }
                    if reply.send(answer).is_err() {
                        tracing::debug!(event = LogEvent::PeerGone.as_str(), "the stop connection closed");
                    }
                }
                Message::CheckAction { by, command, reply } => self.check_action_request(by, command, reply).await,
                Message::RecordAction { text, reply } => self.record_action_request(&text, reply).await,
                Message::Subscribe { team, reply } => {
                    // The receiver is made before the teams are read, and nothing changes between: no event is missed.
                    let events = self.parts.events.subscribe();
                    let teams = self.summaries(team.as_ref());
                    if reply.send((teams, events)).is_err() {
                        tracing::debug!(
                            event = LogEvent::PeerGone.as_str(),
                            "the connection of a subscription closed before the answer"
                        );
                    }
                }
            }
            Ok(())
        })
        .instrument(span)
        .await
    }

    /// The summaries of the teams, or of the one named.
    fn summaries(&self, team: Option<&TeamId>) -> Vec<TeamSummary> {
        self.parts
            .state
            .teams()
            .iter()
            .filter(|known| team.is_none_or(|wanted| known.id() == wanted))
            .map(|known| {
                let mut summary = self.described(known);
                for member in &summary.members {
                    let steps = self.task_plan_summary(&member.task);
                    if !steps.is_empty() {
                        summary.task_plans.insert(member.task.clone(), steps);
                    }
                }
                summary
            })
            .collect()
    }

    /// Asks the owner to start no new run until a lease ends while a restart waits; each request lasts `lease_seconds`
    /// from now, at most 120 seconds, and extends the lease in force but never shortens it.
    ///
    /// # Errors
    /// [`OwnerError`] when the clock cannot be read or the end of the lease does not fit a timestamp.
    pub(super) fn drain_for_restart(&mut self, lease_seconds: u64) -> Result<Reply, OwnerError> {
        let now = Timestamp::now(&self.parts.clock)?;
        let lease = lease_seconds.min(DRAIN_MAX_SECONDS);
        let asked = Timestamp::from_utc(now.as_utc() + time::Duration::seconds(lease.cast_signed()))?;
        // A renewal never shortens the lease in force: a shorter or zero lease keeps the later end.
        let until = self.drain_until.map_or(asked, |current| current.max(asked));
        self.drain_until = Some(until);
        self.resources.set_drain(until);
        Ok(Reply::DrainForRestart { until })
    }

    /// The answer to a request.
    async fn answer(&self, command: &Command) -> Result<Reply, Failure> {
        match command {
            Command::Status(request) => self.status(request.target.as_ref()).await,
            Command::Show(request) => self.show(&request.target).await,
            Command::Run(_) => Err(Failure {
                kind: FailureKind::Internal,
                message: "a run is started by the owner, not answered from the state".to_owned(),
            }),
            Command::Answer(_) => Err(Failure {
                kind: FailureKind::Internal,
                message: "answers are taken by the owner, not answered from the state".to_owned(),
            }),
            Command::Stop(_)
            | Command::Pause(_)
            | Command::Unpause(_)
            | Command::Resume(_)
            | Command::Renew(_)
            | Command::Say(_)
            | Command::Room(_)
            | Command::Vote { .. }
            | Command::Proposals
            | Command::Unhold(_) => Err(Failure {
                kind: FailureKind::Internal,
                message: "the controls are carried out by the owner, not answered from the state".to_owned(),
            }),
            Command::Gate(_) => Err(Failure {
                kind: FailureKind::Internal,
                message: "a gate is queued by the owner, not answered from the state".to_owned(),
            }),
            Command::ResourceRun(_) => Err(Failure {
                kind: FailureKind::Internal,
                message: "a resource run is answered by its own job, not from the state".to_owned(),
            }),
            // A worker request is answered in the request dispatch of `handle`, above this state-side arm: the
            // owner reaches for the bus there. The arm remains for every new dispatch path that reaches the state's answer.
            Command::WorkerRequests(_) => Err(Failure {
                kind: FailureKind::Internal,
                message: "worker requests are answered by the owner, not answered from the state".to_owned(),
            }),
            Command::Subscribe(_) | Command::History(_) | Command::HistoryView(_) => Err(Failure {
                kind: FailureKind::Internal,
                message: "a subscription is made by the connection, not asked of the owner".to_owned(),
            }),
            Command::Remove(_) => Err(Failure {
                kind: FailureKind::Internal,
                message: "a removal is carried out by the owner, not answered from the state".to_owned(),
            }),
            Command::Swap(_) => Err(Failure {
                kind: FailureKind::Internal,
                message: "a swap is carried out by the owner, not answered from the state".to_owned(),
            }),
            Command::Add(_) => Err(Failure {
                kind: FailureKind::Internal,
                message: "an agent is added by the owner, not answered from the state".to_owned(),
            }),
            Command::Accept(_) => Err(Failure {
                kind: FailureKind::Internal,
                message: "an acceptance is carried out by the owner, not answered from the state".to_owned(),
            }),
            // The notification is filed in the request dispatch of `handle`, above this state-side arm: the notice
            // goes to the notifier, not from the state. The arm remains for every dispatch path that reaches here.
            Command::Notify(_) => Err(Failure {
                kind: FailureKind::Internal,
                message: "a notification is filed by the owner, not answered from the state".to_owned(),
            }),
            Command::RestartCheck => match self.queued_runs() {
                Ok(queued) => Ok(self.restart_check_with(queued)),
                Err(error) => Err(Failure {
                    kind: FailureKind::Internal,
                    message: format!("the restart check cannot read the clock: {error}"),
                }),
            },
            Command::DrainForRestart { .. } => Err(Failure {
                kind: FailureKind::Internal,
                message: "a drain is set by the owner, not answered from the state".to_owned(),
            }),
        }
    }

    /// The teams, all or the one a target belongs to.
    async fn status(&self, target: Option<&Target>) -> Result<Reply, Failure> {
        let teams = match target {
            None => self.summaries(None),
            Some(Target::Team(team)) => {
                let found = self.summaries(Some(team));
                if found.is_empty() {
                    return Err(not_found(format!("there is no team {team}")));
                }
                found
            }
            Some(Target::Task(task)) => {
                let mut found = self
                    .parts
                    .state
                    .find_task(task)
                    .map(|found| self.described(found.team))
                    .ok_or_else(|| self.no_such_task(task))?;
                let steps = self.task_plan_summary(task);
                if !steps.is_empty() {
                    found.task_plans.insert(task.clone(), steps);
                }
                vec![found]
            }
            Some(Target::Round(round)) => {
                let mut found = self
                    .parts
                    .state
                    .find_round(round)
                    .map(|(team, _)| self.described(team))
                    .ok_or_else(|| not_found(format!("there is no round {round}")))?;
                if let Some((team, _)) = self.parts.state.find_round(round) {
                    for (_role, member) in team.members_in(round) {
                        let steps = self.task_plan_summary(member.task());
                        if !steps.is_empty() {
                            found.task_plans.insert(member.task().clone(), steps);
                        }
                    }
                }
                vec![found]
            }
        };
        let teams = self.with_acceptance_outcomes(teams).await;
        Ok(match health_to_tell(&self.history) {
            Some(history) => Reply::Overview { teams, history },
            None => Reply::Teams { teams },
        })
    }

    /// The teams with the outcomes of their failed acceptance checks refined from each lead task's stage records.
    ///
    /// A team whose lead or stage records cannot be read keeps its failed acceptance without check outcomes, which
    /// the status line reports as unavailable, so one unreadable team never hides the others.
    async fn with_acceptance_outcomes(&self, mut teams: Vec<TeamSummary>) -> Vec<TeamSummary> {
        for team in &mut teams {
            if !matches!(team.acceptance, Some(AcceptanceSummary::Failed { .. })) {
                continue;
            }
            let task = match self.lead_of(&team.id) {
                Ok(lead) => lead.task,
                Err(error) => {
                    tracing::warn!(
                        event = LogEvent::HistoryRecordIncomplete.as_str(),
                        team = %team.id,
                        error = %error_chain(&error),
                        "the lead of an accepting team cannot be found"
                    );
                    if let Some(AcceptanceSummary::Failed { checks, .. }) = &mut team.acceptance {
                        checks.clear();
                    }
                    continue;
                }
            };
            let records = match self.parts.store.load_stage_records(&task).await {
                Ok(records) => records,
                Err(error) => {
                    tracing::warn!(
                        event = LogEvent::HistoryRecordIncomplete.as_str(),
                        team = %team.id,
                        task = %task,
                        error = %error_chain(&error),
                        "the stage records of an accepting team cannot be read"
                    );
                    if let Some(AcceptanceSummary::Failed { checks, .. }) = &mut team.acceptance {
                        checks.clear();
                    }
                    continue;
                }
            };
            if let Some(acceptance) = team.acceptance.take() {
                team.acceptance = Some(acceptance.with_stage_records(&records));
            }
        }
        teams
    }

    /// A whole team, or one task with its role, or one round with the tasks that worked for it.
    async fn show(&self, target: &Target) -> Result<Reply, Failure> {
        match target {
            Target::Team(team) => self
                .parts
                .state
                .team(team)
                .map(|found| Reply::Team {
                    team: Box::new(found.clone()),
                })
                .ok_or_else(|| not_found(format!("there is no team {team}"))),
            Target::Task(task) => self
                .parts
                .state
                .find_task(task)
                .map(|found| Reply::Task {
                    team: found.team.id().clone(),
                    role: found.role,
                    member: Box::new(found.member.clone()),
                })
                .ok_or_else(|| self.no_such_task(task)),
            Target::Round(round) => {
                let (team, found) = self
                    .parts
                    .state
                    .find_round(round)
                    .ok_or_else(|| not_found(format!("there is no round {round}")))?;
                let tasks = self.round_tasks(team, round)?;
                let mut detail = RoundDetail::new(team, found, tasks);
                for task in &detail.tasks {
                    let steps = self.task_plan_summary(&task.task);
                    if !steps.is_empty() {
                        detail.task_plans.insert(task.task.clone(), steps);
                    }
                }
                detail.waiting = self
                    .watch
                    .github_waits
                    .line_of(team.id(), round, Zone::Utc)
                    .map(|line| format!("GitHub: {line}"))
                    .or_else(|| self.wait_line(team, found));
                let stage_task = detail
                    .pr
                    .as_ref()
                    .and_then(|pr| crate::daemon::pr::publisher_of_pr(team, pr))
                    .or_else(|| crate::daemon::pr::publisher_of_round(team, found));
                if let Some(task) = &stage_task {
                    let records = match self.parts.store.load_stage_records(task).await {
                        Ok(records) => records,
                        Err(error) => {
                            tracing::warn!(
                                event = LogEvent::HistoryRecordIncomplete.as_str(),
                                team = %team.id(),
                                task = %task,
                                error = %error_chain(&error),
                                "the stage records of the round cannot be read"
                            );
                            return Err(Failure {
                                kind: FailureKind::Internal,
                                message: format!("the stage records of round {round} cannot be read"),
                            });
                        }
                    };
                    detail = detail.with_stages(&records);
                    let checks = match self.parts.store.load_checks_record(task).await {
                        Ok(checks) => checks,
                        Err(error) => {
                            tracing::warn!(
                                event = LogEvent::HistoryRecordIncomplete.as_str(),
                                team = %team.id(),
                                task = %task,
                                error = %error_chain(&error),
                                "the checks record of the round cannot be read"
                            );
                            return Err(Failure {
                                kind: FailureKind::Internal,
                                message: format!("the checks record of round {round} cannot be read"),
                            });
                        }
                    };
                    if let Some(checks) = checks {
                        detail = detail.with_allowed_by(&checks);
                    }
                }
                // The status of each task of the round, so a client can drop the wait line when the listing it also
                // asks disagrees: the two replies are made at different moments.
                let statuses = team
                    .members_in(round)
                    .into_iter()
                    .map(|(_role, member)| (member.task().clone(), member.status()))
                    .collect();
                let detail = detail.with_statuses(statuses);
                Ok(Reply::Round {
                    round: Box::new(detail),
                })
            }
        }
    }

    /// Short summaries of the steps of `task`'s plan and their settlement states from the in-memory snapshot.
    fn task_plan_summary(&self, task: &TaskId) -> Vec<PlanStepSummary> {
        self.task_plans.get(task).cloned().unwrap_or_default()
    }

    /// The tasks of `team` that worked for `round`, each with its worktree, its branch and the runs that named the round.
    fn round_tasks(&self, team: &Team, round: &RoundId) -> Result<Vec<RoundTask>, Failure> {
        let internal = |message: String| Failure {
            kind: FailureKind::Internal,
            message,
        };
        team.members_in(round)
            .into_iter()
            .map(|(role, member)| {
                let path = self.parts.store.home().worktree_dir(team.repo(), member.task());
                let worktree = path
                    .to_str()
                    .ok_or_else(|| internal(format!("the worktree {} is not UTF-8 text", path.display())))
                    .and_then(|text| {
                        AbsolutePath::from_str(text).map_err(|error| {
                            internal(format!("the worktree {} cannot be used: {error}", path.display()))
                        })
                    })?;
                let branch = start::work_branch(team, member).map_err(|error| {
                    internal(format!("the branch of task {}: {}", member.task(), error_chain(&error)))
                })?;
                Ok(RoundTask {
                    task: member.task().clone(),
                    role,
                    agent: member.agent().clone(),
                    worktree,
                    branch,
                    runs: member
                        .runs()
                        .iter()
                        .filter(|run| run.rounds().contains(round))
                        .cloned()
                        .collect(),
                })
            })
            .collect()
    }

    // ---- the state ------------------------------------------------------------------------------------------

    /// Makes the run of `task` ready. The role its previous run of this daemon started with decides whether its
    /// coordinator is given the role section again; the role of this run is remembered once the run is ready.
    async fn plan_run(
        &mut self,
        task: &TaskId,
        why: Option<&Why>,
        briefing: Option<Briefed<'_>>,
        last_message: Option<&LastMessage>,
    ) -> Result<Plan, StartProblem> {
        let previous_role = self.roles_started.get(task).copied();
        self.remember_questions_at_start(task).await;
        let planned = {
            let context = Context {
                state: &self.parts.state,
                settings: &self.parts.settings,
                texts: &self.parts.texts,
                team_texts: &self.parts.team_texts,
                question_texts: &self.parts.question_texts,
                rules: &self.parts.rules,
                home: self.parts.store.home(),
                clock: &self.parts.clock,
                why,
                autopilot: self.pulls.as_ref().map(Pulls::texts),
                checks: self.pulls.as_ref().map(Pulls::checks),
            };
            let env = start::PlanEnv {
                ctx: &context,
                task_git: &self.task_git,
            };
            // Boxed: the planning future is large, and the owner's run futures must stay under the size clippy allows.
            Box::pin(plan(
                &env,
                self.parts.zone,
                &mut self.parts.rng,
                task,
                briefing,
                last_message,
                previous_role,
            ))
            .await
        };
        planned.inspect(|_| self.remember_role(task))
    }

    /// Remembers the role `task` is in now, as its run starts with it. A task the state does not hold keeps no entry: its
    /// next reported resume then gets the coordinator role, which is the safe side of the rule.
    fn remember_role(&mut self, task: &TaskId) {
        let role = self.parts.state.find_task(task).map(|found| found.role);
        if let Some(role) = role {
            self.roles_started.insert(task.clone(), role);
        }
    }

    /// Where `task` is: its team, its role and its agent.
    fn locate(&self, task: &TaskId) -> Result<Located, OwnerError> {
        let found = self
            .parts
            .state
            .find_task(task)
            .ok_or_else(|| OwnerError::LostTask { task: task.clone() })?;
        Ok(Located {
            team: found.team.id().clone(),
            role: found.role,
            agent: found.member.agent().name().to_owned(),
        })
    }

    /// The context needed to lay out a notification about `task`, which names the item `task` works on: the one of its
    /// latest round, when `task` is a member's or a solo agent's. A coordinator's task works on no item of its own.
    pub(super) fn notice_context<'a>(
        &'a self,
        task: &'a TaskId,
        time: Timestamp,
        pr: Option<&'a str>,
    ) -> Result<NoticeContext<'a>, OwnerError> {
        self.context_of(task, time, pr, NoticeItem::OfTheTask)
    }

    /// The context needed to lay out a notification about `task` that is about `item`, or about no item.
    pub(super) fn notice_context_for<'a>(
        &'a self,
        task: &'a TaskId,
        time: Timestamp,
        pr: Option<&'a str>,
        item: Option<agent_core::ids::ItemId>,
    ) -> Result<NoticeContext<'a>, OwnerError> {
        self.context_of(task, time, pr, NoticeItem::Named(item))
    }

    /// The context of a notification about `task`, whose item `item` says.
    fn context_of<'a>(
        &'a self,
        task: &'a TaskId,
        time: Timestamp,
        pr: Option<&'a str>,
        item: NoticeItem,
    ) -> Result<NoticeContext<'a>, OwnerError> {
        let found = self
            .parts
            .state
            .find_task(task)
            .ok_or_else(|| OwnerError::LostTask { task: task.clone() })?;
        let (cli, model) = match found.member.agent() {
            agent_core::state::Participant::Normal(name) | agent_core::state::Participant::Worker(name) => {
                self.parts.settings.config.agent(name).map_or((None, None), |a| {
                    (Some(a.cli), a.model.as_ref().map(agent_core::config::ModelName::as_str))
                })
            }
            agent_core::state::Participant::Investigator(name) => {
                self.parts.settings.config.investigator(name).map_or((None, None), |a| {
                    (Some(a.cli), a.model.as_ref().map(agent_core::config::ModelName::as_str))
                })
            }
        };
        let team = found.team.crew().coordinator().is_some().then_some(found.team.id());
        Ok(NoticeContext {
            repo: found.team.repo().as_str(),
            agent: found.member.agent().name(),
            cli,
            model,
            time,
            offset: self.parts.zone,
            task,
            team,
            pr,
            words: TaskWords::rendered(
                found.team.task_list().list(),
                match item {
                    NoticeItem::OfTheTask => item_line_of_task(found.team, found.role, found.member),
                    NoticeItem::Named(named) => named.and_then(|id| named_item_line(found.team, id)),
                },
                task,
                &self.parts.texts,
            )?,
        })
    }

    /// The member of `task`, to change.
    fn member_mut(&mut self, task: &TaskId) -> Result<(Role, agent_core::state::MemberMut<'_>), OwnerError> {
        self.parts
            .state
            .find_task_mut(task)
            .ok_or_else(|| OwnerError::LostTask { task: task.clone() })
    }

    /// Records `cause` on `task` (clearing any prior cause when `None`) and moves it to `status`.
    pub(super) fn move_maybe_idle(
        &mut self,
        task: &TaskId,
        team: &TeamId,
        status: TaskStatus,
        cause: Option<agent_core::state::IdleCause>,
        events: &mut Vec<EventKind>,
    ) -> Result<(), OwnerError> {
        self.member_mut(task)?.1.set_idle(cause);
        self.move_to(task, team, status, events)
    }

    /// Records `cause` on `task` and moves it to `status`, logging `cause` on `task_status_changed`.
    pub(super) fn move_idle(
        &mut self,
        task: &TaskId,
        team: &TeamId,
        status: TaskStatus,
        cause: agent_core::state::IdleCause,
        events: &mut Vec<EventKind>,
    ) -> Result<(), OwnerError> {
        self.member_mut(task)?.1.set_idle(Some(cause));
        self.move_to(task, team, status, events)
    }

    /// Changes the status of `task`, and says so in `events`.
    fn move_to(
        &mut self,
        task: &TaskId,
        team: &TeamId,
        status: TaskStatus,
        events: &mut Vec<EventKind>,
    ) -> Result<(), OwnerError> {
        let rounds = self
            .rounds_of_tasks(std::slice::from_ref(task))
            .iter()
            .map(RoundId::as_str)
            .collect::<Vec<_>>()
            .join(",");
        let (_, mut member) = self.member_mut(task)?;
        let from = member.status();
        member.transition(status).map_err(|source| OwnerError::Status {
            task: task.clone(),
            source,
        })?;
        let cause = member.idle();
        self.parts.state.sync_queued();
        // A task that goes on to anything but a pause is not held by the pause of its account any more: the human
        // stopped or resumed it, or its run goes on.
        if status != TaskStatus::Paused {
            self.parts.state.release_task_from_account(task);
        }
        let span = tracing::error_span!("task", team = %team, rounds = %rounds, task = %task);
        {
            let _entered = span.enter();
            if let Some(cause) = cause {
                tracing::info!(
                    event = LogEvent::TaskStatusChanged.as_str(),
                    from = %from.as_str(),
                    to = %status.as_str(),
                    cause = %cause.as_str(),
                    "task status changed"
                );
            } else {
                tracing::info!(
                    event = LogEvent::TaskStatusChanged.as_str(),
                    from = %from.as_str(),
                    to = %status.as_str(),
                    "task status changed"
                );
            }
        }
        events.push(EventKind::TaskStatus {
            team: team.clone(),
            task: task.clone(),
            status,
        });
        if matches!(status, TaskStatus::Done | TaskStatus::Stopped | TaskStatus::Failed) {
            self.forget_check_build(task);
        } else {
            self.reopen_check_build(task);
        }
        Ok(())
    }

    /// Deletes the warm check build and verify directories of `task` in the background once it has ended: no check of an
    /// ended task reads it, and a task resumed later builds from empty. A check that still holds the build when it
    /// closes removes it then, because the task is marked ended first. A failure is logged and never fails the change
    /// of status.
    fn forget_check_build(&mut self, task: &TaskId) {
        let dir = self.parts.store.home().check_build_dir(task);
        let home = self.parts.store.home().clone();
        let verify_task = task.clone();
        let task_git = self.task_git.clone();
        let repo = self.parts.state.find_task(task).map(|found| found.team.repo().clone());
        self.spawn_check_build_operation(
            task,
            "cannot remove the check build directory of an ended task",
            async move {
                let check_build = agent_runtime::verification::retire_retained(dir).await;
                verify_cleanup::remove_task_verify_directory(&home, &task_git, &verify_task, repo.as_ref()).await;
                check_build
            },
        );
    }

    /// Clears the ended mark of the warm check build of `task` in the background when the task leaves its ended state:
    /// a check that closes after this must keep the build. A failure is logged and never fails the change of status.
    fn reopen_check_build(&mut self, task: &TaskId) {
        let dir = self.parts.store.home().check_build_dir(task);
        self.spawn_check_build_operation(
            task,
            "cannot clear the ended mark of the check build directory of a resumed task",
            async move { agent_runtime::verification::reopen_retained(dir).await },
        );
    }

    /// Runs `operation` in the background, after the operation this owner started earlier for `task`: the ended mark
    /// and its removal of a task, or its clearing on a resume, happen in the order of the status changes. `failure` is
    /// the log message of an operation that fails; the change of status it follows is never failed by it.
    fn spawn_check_build_operation<F>(&mut self, task: &TaskId, failure: &'static str, operation: F)
    where
        F: std::future::Future<Output = Result<(), agent_runtime::verification::VerificationError>> + Send + 'static,
    {
        self.check_build_ops.retain(|_, handle| !handle.is_finished());
        let earlier = self.check_build_ops.remove(task);
        let log_task = task.clone();
        let handle = tokio::spawn(async move {
            if let Some(earlier) = earlier
                && let Err(error) = earlier.await
            {
                tracing::warn!(
                    task = %log_task,
                    error = %error,
                    "an earlier check build operation of the task did not finish"
                );
            }
            if let Err(error) = operation.await {
                tracing::warn!(
                    task = %log_task,
                    error = %agent_runtime::process::error_chain(&error),
                    "{failure}"
                );
            }
        });
        self.check_build_ops.insert(task.clone(), handle);
    }

    /// Records how the run that is going ended, and says so in `events`.
    #[expect(
        clippy::too_many_arguments,
        reason = "the pieces of a run end each come from its own caller; grouping them is a refactoring of its own"
    )]
    fn end_run(
        &mut self,
        task: &TaskId,
        team: &TeamId,
        at: Timestamp,
        end: RunEnd,
        used_tool: bool,
        final_message: Option<&str>,
        events: &mut Vec<EventKind>,
    ) -> Result<(), OwnerError> {
        self.end_run_recorded(
            EndRunRecordInput {
                task,
                team,
                at,
                end,
                used_tool,
                final_message,
                limit_hit: None,
            },
            events,
        )
    }

    /// Records a finished run end (including any cgroup limit hit) in state, logs, history, and `events`.
    fn end_run_recorded(
        &mut self,
        input: EndRunRecordInput<'_>,
        events: &mut Vec<EventKind>,
    ) -> Result<(), OwnerError> {
        let EndRunRecordInput {
            task,
            team,
            at,
            end,
            used_tool,
            final_message,
            limit_hit,
        } = input;
        // The exemption is for the run that was started with it; every ending of a run, normal or not, ends it.
        self.done_exempt.remove(task);
        let (_, mut member) = self.member_mut(task)?;
        let (run, started_at, rounds) = member
            .current_run()
            .map(|run| (run.id().clone(), run.started_at(), run.rounds().to_vec()))
            .ok_or_else(|| OwnerError::Run {
                task: task.clone(),
                source: RunError::NotRunning,
            })?;
        member.note_used_tool(used_tool).map_err(|source| OwnerError::Run {
            task: task.clone(),
            source,
        })?;
        // A clock that was set back during the run must not end it before it started.
        member
            .end_run(at.max(started_at), end.clone())
            .map_err(|source| OwnerError::Run {
                task: task.clone(),
                source,
            })?;
        match &end {
            RunEnd::QuotaExhausted { .. } | RunEnd::RateLimited => {}
            RunEnd::Reported { .. } | RunEnd::NoStatus { .. } | RunEnd::Hung | RunEnd::TurnLimit | RunEnd::Stopped => {
                self.parts.state.record_limit_refusals(task.clone(), 0);
            }
        }
        let stopped_by = self.stop_causes.remove(task).unwrap_or(StopCause::Human);
        let cause = matches!(&end, RunEnd::Stopped).then_some(stopped_by.as_str());
        let rounds_field = rounds.iter().map(RoundId::as_str).collect::<Vec<_>>().join(",");
        let span = tracing::error_span!(
            "run",
            team = %team,
            rounds = %rounds_field,
            task = %task,
            run = %run
        );
        let limit_hit_msg = limit_hit.map(agent_core::cgroup::RunLimitHit::message);
        {
            let _entered = span.enter();
            tracing::info!(
                event = LogEvent::RunEnded.as_str(),
                task = %task,
                run = %run,
                end = ?end,
                cause,
                limit_hit = limit_hit_msg.as_deref(),
                "run ended"
            );
        }
        // A clock that was set back must not end the run before it started in the history either.
        let stop_cause = matches!(&end, RunEnd::Stopped)
            .then_some(stopped_by)
            .filter(|cause| *cause != StopCause::Human);
        self.record_run_end_with_cause(&run, at.max(started_at), &end, final_message, stop_cause);
        for round in &rounds {
            self.queue_checkpoint(at, team, round, CheckpointCause::RunEnded, Some(task), None);
        }
        events.push(EventKind::RunEnded {
            team: team.clone(),
            task: task.clone(),
            run,
            rounds,
            end,
        });
        Ok(())
    }

    /// Records the session the CLI named for the run that is going, when it is not the one the run began with.
    fn attach_session(&mut self, task: &TaskId, session: Option<CliSessionId>) -> Result<(), OwnerError> {
        let Some(session) = session else {
            return Ok(());
        };
        let session = SessionId::from_str(session.as_str())?;
        let (_, mut member) = self.member_mut(task)?;
        if member.current_run().and_then(|run| run.session()) == Some(&session) {
            return Ok(());
        }
        member.attach_session(session).map_err(|source| OwnerError::Run {
            task: task.clone(),
            source,
        })
    }

    /// Forgets the session the daemon named for the current run of `task`: a run that was stopped before the CLI
    /// started its session keeps none behind.
    ///
    /// # Errors
    /// [`OwnerError::LostTask`] when `task` has no member, [`OwnerError::Run`] when no run of it is going.
    fn forget_unnamed_session(&mut self, task: &TaskId) -> Result<(), OwnerError> {
        let (_, mut member) = self.member_mut(task)?;
        member.forget_unnamed_session().map_err(|source| OwnerError::Run {
            task: task.clone(),
            source,
        })
    }

    /// Saves the state, then tells the subscribers and the human what changed.
    async fn commit(
        &mut self,
        task: &TaskId,
        located: &Located,
        at: Timestamp,
        events: Vec<EventKind>,
        notice: Option<Notice>,
    ) -> Result<(), OwnerError> {
        self.parts.state.record_activities(Timestamp::now(&self.parts.clock)?);
        self.save().await?;
        for kind in events {
            self.publish(at, kind);
        }
        if let Some(team) = self.parts.state.team(&located.team) {
            self.publish(
                at,
                EventKind::TeamUpdated {
                    summary: Box::new(self.described(team)),
                },
            );
        }
        if let Some(notice) = notice {
            match self.notice_context(task, at, None) {
                Ok(context) => match notice.render(&self.parts.texts, &context) {
                    Ok(notification) => self.notify(at, located, task, notification),
                    Err(error) => tracing::error!(
                        event = LogEvent::NotificationFailed.as_str(),
                        task = %task,
                        error = %error_chain(&error),
                        "the notification of a task cannot be made"
                    ),
                },
                Err(error) => tracing::error!(
                    event = LogEvent::NotificationFailed.as_str(),
                    task = %task,
                    error = %error_chain(&error),
                    "a notification has no task context"
                ),
            }
        }
        Ok(())
    }

    /// Runs the work of one tick of the owner's loop: the heartbeat, the scans and the deadlines of the room.
    ///
    /// # Errors
    /// [`OwnerError`] when the clock or a step that must succeed fails; the loop then ends with it.
    pub(super) async fn on_tick(&mut self, alive_at: &mut Option<Timestamp>) -> Result<(), OwnerError> {
        let started = Timestamp::now(&self.parts.clock)?;
        let now = Timestamp::now(&self.parts.clock)?;
        if alive_at.is_none_or(|last| (now.as_utc() - last.as_utc()).whole_seconds() >= HEARTBEAT_SECONDS) {
            self.write_heartbeat(now, alive_at).await;
        }
        self.wake_due().await?;
        self.look_at_every_team();
        self.retry_stage_observations().await?;
        self.judge_refused_saves().await?;
        self.check_lead_shifts().await?;
        self.expire_room_turn(now).await?;
        self.expire_proposals(now).await?;
        let ended = Timestamp::now(&self.parts.clock)?;
        self.note_busy(OwnerStep::Tick, started, ended);
        Ok(())
    }

    /// Saves the state.
    async fn save(&self) -> Result<(), OwnerError> {
        if let Err(error) = self.parts.store.save(&self.parts.state).await {
            let chain = error_chain(&error);
            tracing::error!(
                event = LogEvent::StateSaveFailed.as_str(),
                error = %chain,
                "state.json cannot be saved"
            );
            if let Err(notify_err) = self.parts.notifier.notify_emergency(&chain).await {
                tracing::warn!(
                    event = LogEvent::NotificationFailed.as_str(),
                    error = %error_chain(&notify_err),
                    "emergency notification failed"
                );
            }
            return Err(OwnerError::Store(error));
        }
        Ok(())
    }

    /// Sends an event to the subscribers.
    fn publish(&self, at: Timestamp, kind: EventKind) {
        if self.parts.events.send(Event::new(at, kind)).is_err() {
            // `send` fails when nobody is subscribed: the event is for nobody.
            tracing::trace!("an event had no subscriber");
        }
    }

    /// Queues a notification for the human.
    fn notify(&self, at: Timestamp, located: &Located, task: &TaskId, notification: Notification) {
        let delivery = Delivery {
            at,
            rounds: self.rounds_of_tasks(std::slice::from_ref(task)),
            subject: super::notifier::DeliverySubject::Task {
                team: located.team.clone(),
                task: task.clone(),
            },
            notification,
        };
        if let Err(error) = self.parts.notices.try_send(delivery) {
            // The human is told through files and a command, not through the state: a notification that cannot be
            // queued is logged, and the task goes on.
            tracing::error!(
                event = LogEvent::NotificationFailed.as_str(),
                task = %task,
                %error,
                "a notification could not be queued"
            );
        }
    }

    /// Notifies the human that open rounds wait for disk space.
    pub(super) async fn notify_rounds_waiting(&mut self, free_bytes: u64, min_gb: u64) {
        let free_gb = free_bytes / GIBIBYTE;
        let values = match agent_core::prompt::Variables::new()
            .with("free", free_gb.to_string())
            .and_then(|v| v.with("min", min_gb.to_string()))
        {
            Ok(values) => values,
            Err(error) => {
                tracing::warn!(error = %error_chain(&error), "cannot build the variables of the disk wait notice");
                return;
            }
        };
        let rendered = match self
            .parts
            .texts
            .render(agent_core::prompt::HarnessPrompt::NoticeDiskWait, &values)
        {
            Ok(rendered) => rendered,
            Err(error) => {
                tracing::warn!(error = %error_chain(&error), "cannot render the disk wait notice");
                return;
            }
        };
        let mut split = rendered.splitn(2, '\n');
        let title = split.next().unwrap_or("Rounds waiting for free disk space").trim();
        let body = split.next().unwrap_or_default().trim();
        self.deliver(title, body, "disk wait notice").await;
    }
}

/// Emits the corresponding `warn` event when a run ended without a status line, hit a limit, or hung.
fn log_unusual_end(end: &RunEnd, limit_hit: Option<agent_core::cgroup::RunLimitHit>) {
    match end {
        RunEnd::NoStatus { exit_code } => {
            let reason = limit_hit.map(agent_core::cgroup::RunLimitHit::message);
            tracing::warn!(
                event = LogEvent::RunEndedWithoutStatus.as_str(),
                exit_code = ?exit_code,
                reason = reason.as_deref(),
                "a run ended without a STATUS line"
            );
        }
        RunEnd::QuotaExhausted { resets_at } => {
            tracing::warn!(
                event = LogEvent::RunQuotaExhausted.as_str(),
                resets_at = ?resets_at,
                "a run hit a quota limit and paused its task"
            );
        }
        RunEnd::RateLimited => {
            tracing::warn!(
                event = LogEvent::RunRateLimited.as_str(),
                "a run hit a rate limit and paused its task"
            );
        }
        RunEnd::Hung => {
            tracing::warn!(
                event = LogEvent::RunHung.as_str(),
                "a run hung and was stopped by the watchdog"
            );
        }
        RunEnd::Reported { .. } | RunEnd::Stopped | RunEnd::TurnLimit => {}
    }
}

/// The answer for something that is not there.
fn not_found(message: String) -> Failure {
    Failure {
        kind: FailureKind::NotFound,
        message,
    }
}

/// The callsite of an owner request span.
static OWNER_REQUEST_CALLSITE: tracing::callsite::DefaultCallsite =
    tracing::callsite::DefaultCallsite::new(&OWNER_REQUEST_METADATA);

/// The metadata of an owner request span.
static OWNER_REQUEST_METADATA: tracing::Metadata<'static> = tracing::Metadata::new(
    "request",
    module_path!(),
    tracing::Level::DEBUG,
    Some(file!()),
    Some(line!()),
    Some(module_path!()),
    tracing::field::FieldSet::new(&[], tracing::callsite::Identifier(&OWNER_REQUEST_CALLSITE)),
    tracing::metadata::Kind::SPAN,
);

/// Builds the span around one owner request through [`tracing::Span::new`] so a subscriber installed with
/// [`tracing::subscriber::with_default`] sees it even when another thread without a subscriber ran first.
fn owner_request_span() -> tracing::Span {
    agent_runtime::history::ensure_scoped_callsites();
    let fields = OWNER_REQUEST_METADATA.fields();
    let pairs: [(&tracing::field::Field, Option<&dyn tracing::field::Value>); 0] = [];
    tracing::Span::new(&OWNER_REQUEST_METADATA, &fields.value_set(&pairs))
}

/// Which item a notification names.
#[derive(Debug, Clone, Copy)]
enum NoticeItem {
    /// The item the task works on, from its latest round.
    OfTheTask,
    /// This item, or none: the notification says what it is about.
    Named(Option<agent_core::ids::ItemId>),
}

/// The line that names the item `member`, of role `role`, works on in a notification: its number and its full title, or
/// the part's; none for a coordinator, whose task is no item's, when its latest run is for no item (a list without
/// items) or when the list does not have it.
fn item_line_of_task(team: &agent_core::state::Team, role: Role, member: &agent_core::state::Member) -> Option<String> {
    match role {
        Role::Coordinator | Role::Investigator | Role::Security => None,
        Role::Solo | Role::Member | Role::Worker | Role::Reviewer => {
            let rounds = member.runs().last()?.rounds();
            let round = rounds
                .iter()
                .rev()
                .filter_map(|id| team.round(id))
                .find(|round| round.item().is_some())?;
            item_line(team.task_list().list(), team.splits(), round.item()?, round.part())
        }
    }
}

/// The line that names `item` in a notification, with the part its latest round is for, if any.
fn named_item_line(team: &agent_core::state::Team, item: agent_core::ids::ItemId) -> Option<String> {
    item_line(
        team.task_list().list(),
        team.splits(),
        item,
        team.round_of(item).and_then(agent_core::state::Round::part),
    )
}

/// Upgrades hand-overs saved before bus replacement existed, without duplicating an already recorded operation.
fn queue_legacy_team_replaces(state: &mut agent_core::state::State) {
    let pending: Vec<_> = state
        .teams()
        .iter()
        .filter(|team| !super::team::is_finished(team) || !super::team::closing_transitions(team).is_empty())
        .flat_map(|team| {
            team.crew().roster().into_iter().filter_map(move |(role, member)| {
                if matches!(
                    role,
                    agent_core::kinds::Role::Coordinator | agent_core::kinds::Role::Member
                ) && member.bus_agent() != member.agent()
                    && !bus_records::is_trade(team, &member.bus_agent().agent_name(), &member.agent().agent_name())
                {
                    Some((
                        team.id().clone(),
                        member.bus_agent().agent_name(),
                        member.agent().agent_name(),
                    ))
                } else {
                    None
                }
            })
        })
        .collect();
    for (team, from, to) in pending {
        if !state
            .pending_team_replaces()
            .iter()
            .any(|pending| pending.team == team && pending.to == to)
        {
            state.record_pending_team_replace(team, from, to);
        }
    }
}

/// A plan read failure exposed to the gate without the checkpoint notification digest.
#[derive(Debug, thiserror::Error)]
pub(super) enum GatePlanFileError {
    /// The plan file cannot be read; the gate may continue.
    #[error("cannot read .agent/plan.md")]
    Read(#[source] agent_runtime::text_file::TextFileError),
    /// The plan text must be repaired before gating.
    #[error("the plan file is not a plan")]
    Parse {
        /// The parser's line and reason.
        #[source]
        source: agent_core::plan::PlanError,
    },
}

/// Reads the same plan as checkpoints, without exposing their private notification digest.
///
/// # Errors
/// [`GatePlanFileError`] if reading or parsing the plan fails.
pub(super) async fn try_read_plan(
    worktree: &AbsolutePath,
) -> Result<Option<agent_core::plan::Plan>, GatePlanFileError> {
    briefing::try_read_plan(worktree).await.map_err(|error| match error {
        briefing::PlanFileError::Read(source) => GatePlanFileError::Read(source),
        briefing::PlanFileError::Parse { source, .. } => GatePlanFileError::Parse { source },
    })
}

/// Whether a finished run settled as a hang or another outcome, for takeover stop classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FinishStopKind {
    /// The run hung (`Settled::Hung`), so a takeover stop is [`agent_core::state::IdleCause::HungToLead`].
    Hung,
    /// Any other settled outcome, so a takeover stop is [`agent_core::state::IdleCause::WorkToLead`].
    Other,
}

/// Computes the [`agent_core::state::IdleCause`] for a finished run transitioning to `status`.
fn idle_cause_for_finish(
    status: TaskStatus,
    halt: Option<Halt>,
    stop_cause: Option<StopCause>,
    stop_kind: FinishStopKind,
    end: &RunEnd,
    role: Role,
) -> Option<agent_core::state::IdleCause> {
    match status {
        TaskStatus::Stopped => Some(if halt == Some(Halt::Stop) {
            agent_core::state::IdleCause::Stopped(stop_cause.unwrap_or(StopCause::Human))
        } else {
            match stop_kind {
                FinishStopKind::Hung => agent_core::state::IdleCause::HungToLead,
                FinishStopKind::Other => agent_core::state::IdleCause::WorkToLead,
            }
        }),
        TaskStatus::Waiting => {
            if matches!(
                end,
                RunEnd::Reported {
                    outcome: RunOutcome::Sleeping
                }
            ) {
                Some(agent_core::state::IdleCause::Sleeping)
            } else if role == Role::Solo {
                Some(agent_core::state::IdleCause::ItemInFlight)
            } else if role == Role::Reviewer {
                Some(agent_core::state::IdleCause::NextReview)
            } else {
                None
            }
        }
        TaskStatus::Queued
        | TaskStatus::Running
        | TaskStatus::Questions
        | TaskStatus::Paused
        | TaskStatus::Failed
        | TaskStatus::Done => None,
    }
}

/// Builds an isolated [`TaskGit`] for unit tests that call `rounds::prompts::sections_for` directly without an [`Owner`].
#[cfg(test)]
pub(in crate::daemon::owner) fn test_task_git(home: agent_runtime::store::Home) -> agent_runtime::git::task::TaskGit {
    agent_runtime::git::task::TaskGit::new(home)
}

/// Inputs for [`Owner::end_run_recorded`].
struct EndRunRecordInput<'a> {
    /// Task whose run ended.
    task: &'a TaskId,
    /// Team owning the task.
    team: &'a TeamId,
    /// Timestamp of the run end.
    at: Timestamp,
    /// How the run ended.
    end: RunEnd,
    /// Whether the run invoked a tool step.
    used_tool: bool,
    /// Final message reported by the CLI, if any.
    final_message: Option<&'a str>,
    /// Cgroup resource limit hit detected before teardown, if any.
    limit_hit: Option<agent_core::cgroup::RunLimitHit>,
}

/// Classifies whether a settled run ended from a watchdog hang for idle-cause reporting.
const fn finish_stop_kind(settled: &Settled) -> FinishStopKind {
    match settled {
        Settled::Hung => FinishStopKind::Hung,
        Settled::Status(_)
        | Settled::Failed(_)
        | Settled::Questions
        | Settled::Paused(_)
        | Settled::TurnLimit
        | Settled::NoStatus { .. } => FinishStopKind::Other,
    }
}

/// Appends `reason` to an agent-supplied failure message without losing the agent's own words.
fn append_limit_reason(message: &str, reason: &str) -> String {
    if message.trim().is_empty() {
        reason.to_owned()
    } else {
        format!("{message}\n\n{reason}")
    }
}

/// Applies a cgroup `limit_hit` to the `notice` settled for a finished run.
///
/// Replaces a generic no-status/run-failed notice with [`Notice::RunLimitHit`], appends the limit-hit sentence
/// to [`Notice::Failed`] and [`Notice::FailedNoTool`] without dropping the agent's message, supplies a notice when a
/// process-limit hit occurred on an otherwise silent run, and never overwrites a questions or pause notice.
fn apply_limit_hit_notice(
    notice: Option<Notice>,
    limit_hit: Option<agent_core::cgroup::RunLimitHit>,
) -> Option<Notice> {
    let Some(hit) = limit_hit else {
        return notice;
    };
    let reason = hit.message();
    match notice {
        None => match hit {
            agent_core::cgroup::RunLimitHit::Processes { .. } => Some(Notice::RunLimitHit { reason }),
            agent_core::cgroup::RunLimitHit::Memory { .. } => None,
        },
        Some(Notice::Failed { message }) => Some(Notice::Failed {
            message: append_limit_reason(&message, &reason),
        }),
        Some(Notice::FailedNoTool { message }) => Some(Notice::FailedNoTool {
            message: append_limit_reason(&message, &reason),
        }),
        Some(Notice::NoStatus { .. } | Notice::RunFailed { .. }) => Some(Notice::RunLimitHit { reason }),
        Some(other) => Some(other),
    }
}

#[cfg(test)]
mod git_boundary_tests;
#[cfg(test)]
mod idle_tests;
#[cfg(test)]
mod limit_hit_tests;
#[cfg(test)]
mod sandbox_tests;

/// Opens the optional question watcher, retaining socket-based answers when it is unavailable.
fn question_watcher() -> (Option<Watcher>, Option<Saves>) {
    match Watcher::new() {
        Ok((watcher, saves)) => (Some(watcher), Some(saves)),
        Err(error) => {
            // The daemon is useful without it: the answers still come through `agent answer` and the dashboard.
            tracing::warn!(
                event = LogEvent::QuestionsFileInvalid.as_str(),
                error = %error_chain(&error),
                "the questions files are not watched: a saved answer is not noticed"
            );
            (None, None)
        }
    }
}

#[cfg(test)]
mod records_tests;
#[cfg(test)]
mod rules_tests;
