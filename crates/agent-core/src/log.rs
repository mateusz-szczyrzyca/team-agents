//! The daemon's own structured log: its levels ([`LogLevel`]), its fixed event names ([`LogEvent`]), and the records it
//! writes to `history.db` ([`LogRecord`], [`LogEntry`]); see `docs/log.md`.

pub mod render;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::num::NonZeroU64;

use serde::{Deserialize, Serialize};

use crate::history::{Cut, MaxTextBytes, UnknownCutField};
use crate::ids::{RoundId, RunId, TaskId, TeamId};
use crate::kinds::{Keyword, UnknownKeyword};
use crate::state::{StageCheckOutcome, Timestamp};

/// The fields of a [`LogEntry`] that [`MaxTextBytes`] may cut.
pub const KNOWN_LOG_CUT_FIELDS: &[&str] = &["fields", "message"];

/// The severity of a daemon log event, in order from highest (`Error`) to lowest (`Debug`).
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    Hash,
    PartialOrd,
    Ord,
    Serialize,
    Deserialize,
    strum::Display,
    strum::EnumString,
    strum::IntoStaticStr,
    strum::VariantArray,
    strum::VariantNames,
)]
#[serde(try_from = "String", into = "&'static str")]
#[strum(
    serialize_all = "snake_case",
    parse_err_ty = UnknownKeyword,
    parse_err_fn = UnknownKeyword::of::<LogLevel>,
)]
pub enum LogLevel {
    /// Something broke or could not be done.
    Error,
    /// A failure the daemon recovers from or retries.
    Warn,
    /// Every change of a team, round, item, task, or run.
    #[default]
    Info,
    /// Every decision that takes action and every outside call.
    Debug,
}

impl Keyword for LogLevel {
    const WHAT: &'static str = "log level";
}

impl LogLevel {
    /// Every [`LogLevel`] in severity order.
    pub const ALL: &'static [Self] = <Self as strum::VariantArray>::VARIANTS;

    /// The keyword of this level (`error`, `warn`, `info`, `debug`).
    #[must_use]
    pub fn as_str(self) -> &'static str {
        self.into()
    }

    /// Whether a configured threshold of `self` keeps an event of `event_level`.
    #[must_use]
    pub const fn keeps(self, event_level: Self) -> bool {
        (event_level as u8) <= (self as u8)
    }
}

impl TryFrom<String> for LogLevel {
    type Error = UnknownKeyword;

    fn try_from(text: String) -> Result<Self, UnknownKeyword> {
        text.parse()
    }
}

/// Every event name the daemon logs (`docs/log.md`).
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Hash,
    PartialOrd,
    Ord,
    Serialize,
    Deserialize,
    strum::Display,
    strum::EnumString,
    strum::IntoStaticStr,
    strum::VariantArray,
    strum::VariantNames,
)]
#[serde(try_from = "String", into = "&'static str")]
#[strum(
    serialize_all = "snake_case",
    parse_err_ty = UnknownKeyword,
    parse_err_fn = UnknownKeyword::of::<LogEvent>,
)]
pub enum LogEvent {
    /// A line of a model CLI's output cannot be read as its event format.
    CliOutputUnreadable,
    /// A model CLI run cannot start, ends without reporting a status or a reviewer's verdict, or fails.
    RunEndedWithoutStatus,
    /// A first failed run without a tool call is queued once in a new session.
    RunNoToolRetry,
    /// The retry also failed without a tool call; this agent needs its configuration checked.
    RunNoToolFailed,
    /// The hang watchdog stops a silent run.
    RunHung,
    /// A run stops because its model quota is exhausted.
    RunQuotaExhausted,
    /// A run stops because of a rate limit.
    RunRateLimited,
    /// An `agentbus` operation fails and what waits for it is retried or dropped.
    BusDown,
    /// A sandboxed run cannot be connected to its daemon-hosted bus.
    BusHostFailed,
    /// A `git` call, worktree operation or branch operation fails or is retried.
    GitCallFailed,
    /// A daemon `git` operation refuses missing creation records or changed task/verification metadata.
    GitBoundaryRefused,
    /// A GitHub API call, a publication or a merge fails or is retried, or the home has no GitHub token.
    GithubCallFailed,
    /// A gate command cannot start or be recorded.
    GateCannotStart,
    /// A gate finds a plan that cannot be read or parsed; a parser failure refuses the gate.
    GatePlanUnreadable,
    /// A gate command exceeds its timeout and is killed.
    GateTimedOut,
    /// A gate waited for the machine test lock in one stretch longer than the limit and is stopped as a busy lock.
    GateLockWaitExpired,
    /// A gate runs on or leaves a dirty worktree or moves `HEAD`.
    GateDirtyTree,
    /// A full log of a failed gate step cannot be copied next to the gate's log; the gate's outcome is not changed.
    GateLogCopyFailed,
    /// A recorded gate started running for a task at a commit. Fields: `task`, `head`.
    GateStarted,
    /// A gate ended with a record (`task`, `team`, `head`, `outcome`, `log`).
    GateFinished,
    /// A queued gate was not run because the reviewer's or investigator's run that asked for it has ended (`task`, `team`).
    GateDropped,
    /// The daemon's state file or the activity log of a task cannot be saved.
    StateSaveFailed,
    /// A questions file is missing or not valid, or cannot be prepared, watched or opened.
    QuestionsFileInvalid,
    /// An agent, investigator, or repository named in the state or a request is no longer in `agents.toml`.
    ConfigurationNameMissing,
    /// A start or restart of the daemon found an interrupted run or a host fallback and corrected it.
    RestartCorrected,
    /// A snapshot of a task's worktree cannot be taken; the daemon goes on without it.
    SnapshotFailed,
    /// A snapshot of a task's worktree is bigger than `[snapshot] warn_mb`; it is kept, and its size is logged.
    SnapshotLarge,
    /// A client connection, subscription or request cannot be accepted or is refused.
    RequestRefused,
    /// A request of the command line or the dashboard, or of an agent's run, is refused before dispatch by the
    /// control authorization. Fields: `command`, and `task` and `run` for a run's credential. Never the credential.
    ControlRefused,
    /// A task or thread in the daemon panicked.
    DaemonPanicked,
    /// A task of the daemon (a side task or the task of a client connection) ends with an error it does not handle.
    DaemonTaskFailed,
    /// A team that was formed is not started because of a fault of the daemon, not of the request.
    TeamNotStarted,
    /// A notification for the human cannot be made, timed, queued or delivered.
    NotificationFailed,
    /// A record of the history cannot be made as it should: it is left out, counted as lost or made with a fallback.
    HistoryRecordIncomplete,
    /// A team is started or closed.
    TeamChanged,
    /// The daemon repaired the crossed task bindings of two team members.
    MembersTraded,
    /// A solo task ended with `SPLIT: <item>`: a solo task cannot split, and the human was told.
    SplitRefusedSolo,
    /// A member or coordinator whose plan does not read was told so on the bus, once for each text of the plan.
    PlanUnreadableTold,
    /// A team on a list without items closed with commits on its lead's branch: nothing publishes them, so the human is told.
    ItemlessWorkUnpublished,
    /// A per-item coordinator that holds no item has unpublished commits on its branch: nothing publishes them, so it is
    /// told on the bus with the count of its commits and the items of its team.
    CoordinatorWorkUnpublished,
    /// A team was removed, with its preserved bundle and released bytes.
    TeamRemoved,
    /// A round is opened or closed.
    RoundChanged,
    /// The daemon woke an idle round with no obligation; fields: team, round, task, count.
    RoundNothingWoken,
    /// An accepted delivery ended because its pull request was closed without merging.
    DeliveryClosed,
    /// An item's phase changes.
    ItemPhaseChanged,
    /// A task's status changes.
    TaskStatusChanged,
    /// A model CLI run starts.
    RunStarted,
    /// A model CLI run ends.
    RunEnded,
    /// The daemon has opened its state and its history and serves its socket.
    DaemonStarted,
    /// A startup records the interval since the daemon last wrote its heartbeat.
    DaemonOutageRecorded,
    /// Legacy daemon-authored records of a task were moved into protected storage.
    RecordsMoved,
    /// A signal (`SIGTERM` or `SIGINT`) asks the daemon to stop.
    DaemonStopRequested,
    /// Everything of the daemon but its history has ended: the last record of a daemon that ended cleanly.
    DaemonStopped,
    /// A request for a worker is given to a worker.
    RequestDelegated,
    /// The open questions of a task are answered, with the channel of the answer.
    QuestionsAnswered,
    /// The human used a control (stop, pause, unpause, resume) and it reached its tasks.
    ControlUsed,
    /// A run with Serena that searched code without it was told once to find code with Serena.
    SerenaReminded,
    /// The bus refused the reminder of Serena for a run on domain grounds; it is dropped and not tried again.
    SerenaReminderRefused,
    /// The checks before a review send a round back to its team, ask the human, or take the human's answer.
    ChecksDecided,
    /// The human's copy of a questions file that names a finding as accepted could not be read; that copy names nothing.
    AcceptanceCopyUnread,
    /// A step check was refused by the busy test lock and will be run again after a wait.
    PlanCheckLockBusy,
    /// A step check waited in line for the test lock longer than its limit and was stopped without a judgement; the
    /// wait is not a failed check.
    PlanCheckNotJudged,
    /// The reviews of a pull request are asked for.
    ReviewsRequested,
    /// An independent investigator starts the security check of an approved pull request.
    SecurityCheckStarted,
    /// The security check of an approved pull request is skipped: its diff touches no path the check is configured for.
    SecurityCheckSkipped,
    /// The final answer of a security checker is read and acted on: pass, block, a question to the human, or a report
    /// that cannot be read.
    SecurityCheckEnded,
    /// A reviewer's report comes when no review waits for it: it is kept or left out, and changes nothing.
    ReviewReportLate,
    /// A notification for the human is delivered.
    NotificationSent,
    /// A new questions file is opened in the editor, or is not because the editor is not there.
    QuestionsFileOpened,
    /// A build directory was removed to release disk space.
    BuildDirectoryRemoved,
    /// A leftover checkout or a task's verify directory under `verify/<task>/` was removed.
    VerifyCheckoutRemoved,
    /// A pure decision of `agent_core::decide` takes action, with its input and result.
    DecisionTaken,
    /// An outside call (`git`, `agentbus`, GitHub API, model CLI) completes, with its duration and outcome.
    OutsideCallCompleted,
    /// The other end of an answer (a client of the socket, or a task of the daemon) was gone before the answer.
    PeerGone,
    /// A step of the owner that calls GitHub or git failed and waits to be tried again.
    GithubStepWaiting,
    /// A step of the owner that waited for GitHub or git goes through.
    GithubStepResumed,
    /// A task whose agent was refused by its provider (rate limit, overload, quota) after its retries is handed over to a
    /// free agent the configuration's refusal replacement chose.
    TaskAgentChanged,
    /// A task whose runs went bad after the last new session is handed over: to another agent, which holds it from now
    /// on, or, for a member's work, to its team's lead.
    TaskHandedOver,
    /// No agent is free to take over a task whose agent was refused by its provider; the task stays paused until the
    /// earliest return of a refused candidate.
    TaskWaitForFreeAgent,
    /// A queued task waits for its agent, which runs another task at its limit of runs; the task starts when that run ends.
    TaskWaitsForAgent,
    /// What the harness keeps for a worker's request cannot be used: its file is damaged, unreadable or holds another
    /// request than its name says, a stage cannot be written, or the file, the output of its check or the wording of its answer
    /// fails; the request is settled as a wrong result, or its answer falls back, and the daemon goes on.
    WorkerRequestDamaged,
    /// An interrupted request reached its no-result bound and was returned to the requester.
    WorkerRequestReturned,
    /// An interrupted request retained its workspace and returned to the queue.
    WorkerRequestRequeued,
    /// A run that held uncommitted work past both bounds of `[commit_reminder]` was told once on the bus to commit it.
    CommitReminded,
    /// A run reminded to commit was seen at a new commit: the reminder was followed.
    CommitFollowed,
    /// A session whose context reached the share of its bound that `[commit_reminder] context_percent` names was told
    /// once on the bus to commit and to write down where it is.
    ContextReminded,
    /// A run that ignored the reminder to commit for `[commit_reminder] cut_after` minutes was stopped, to be resumed in
    /// its session with the order to commit.
    CommitCut,
    /// A request that no worker of the pool took for `[workers] wait_seconds` was failed and returned to its requester.
    WorkerWaitReturned,
    /// The harness queued a marked plan step on behalf of its holder.
    WorkerStepGiven,
    /// Task-authored worker steps were written into an absent initial plan.
    PlanSeeded,
    /// An old task list has a malformed worker block; the daemon left it as text.
    WorkerStepsUnread,
    /// A marked plan step could not be queued, with the bus refusal cause.
    WorkerStepWaiting,
    /// A marked step returned permanently to its holder after waiting or failed tries.
    WorkerStepHandedBack,
    /// The harness rated `used` the result of a worker's step it asked for, when that result was brought in or passed on
    /// as a report; a rating the holder gave first is kept and not logged.
    WorkerResultRated,
    /// A worker's request ended: its result was settled (or the request went back to the queue or was returned for its
    /// interruptions), with who asked, who served, the try, the outcome, the time it took and what it cost.
    WorkerRequestEnded,
    /// The pool now serves a worker last because too many recent judged results were bad.
    WorkerDeprioritised,
    /// The pool serves a worker in its normal turn again after its recent results improved.
    WorkerRestored,
    /// A failed gate that ended after a member's or coordinator's run is given to a worker to read: the worker was asked
    /// (`task`, `request`, `head`, `log`).
    GateTriageAsked,
    /// A failed gate was not given to a worker because the bus refused or failed; the holder is woken with the usual
    /// text (`task`, `head`, `error`).
    GateTriageNotAsked,
    /// A worker was asked to run the repository's checklist on a round's diff before the review (`task`, `request`,
    /// `items`, `stage`).
    ReviewChecklistAsked,
    /// The checklist of a round ended, was not waited for or could not be asked, and the round goes on (`task`,
    /// `request` when asked, `outcome`, and `error` when it was not asked).
    ReviewChecklistEnded,
    /// The daemon switched a task's worktree to the branch of the item the run works on, because another branch (or a
    /// detached HEAD) was out and the tree was clean.
    WorktreeSwitched,
    /// The daemon did not put a task's worktree on the branch of the item the run works on: the tree has changes that a
    /// switch would lose, or the switch failed. The run starts anyway.
    WorktreeSwitchRefused,
    /// The harness was to publish an item's branch while the lead's worktree had another branch out and no gate had passed at
    /// the tip of the item's branch: nothing was pushed, and the lead was sent back to switch and run the gate.
    PublishOffBranch,
    /// A `PerItem` branch carried commits from another item or a merge of a branch other than the base: nothing was
    /// pushed, and the holder was sent back to clean its branch. Fields: `team`, `item`, `from_items`, `merges`.
    PublishForeignCommits,
    /// Publication stopped because GitHub reports that the pull request is merged or closed.
    PublishSkipped,
    /// An investigator starts a new task for a queued request.
    InvestigationStarted,
    /// The investigator's complete answer is delivered to the requester.
    InvestigationAnswered,
    /// An investigation notice could not be delivered and is retained, or was dropped for an ended requester.
    InvestigationUndelivered,
    /// The daemon filed an automatic conflict investigation for an item.
    MergeConflictInvestigated,
    /// The daemon selected one approved per-item PR for a repository in this look.
    MergeQueueNext,
    /// The daemon merged the current base into an approved per-item PR and pushed the merge commit to its branch.
    MergeBaseUpdated,
    /// The gate of the harness did not pass on an approved per-item PR's head after its base merge.
    MergeBaseGateFailed,
    /// The daemon wrote the release commit of an approved per-item PR in a repository with a release table: it raised the
    /// versions, updated `Cargo.lock`, wrote the `WhatsNew` entry and removed the fragment, and pushed the commit.
    ReleaseCommitMade,
    /// The daemon resolved a conflict of a base merge that was only in files it owns (version lines, the `WhatsNew` file) by
    /// taking the base's side.
    ReleaseConflictResolved,
    /// An investigation with an unsupported kind is failed without starting a task.
    InvestigationKindUnknown,
    /// An unfinished investigation is queued for a different investigator.
    InvestigationRequeued,
    /// An investigation ends without an answer.
    InvestigationFailed,
    /// A checkpoint of a round could not be taken or recorded: the round goes on without it.
    CheckpointFailed,
    /// Findings were selected and durably marked as shown before a run.
    FindingsShown,
    /// Optional findings could not be loaded or prepared; the run starts without them.
    FindingsUnavailable,
    /// A lead task reached its shift boundary but no eligible replacement agent was free; logged once per shift.
    ShiftNoFreeAgent,
    /// A share of an item was given to a free member, who is told to answer it in its task's share file.
    ShareGiven,
    /// A member that holds a share was reminded once to answer it, after one share answer period.
    ShareReminded,
    /// A share went back to the holder of its item: no free member took it within one period, or its member did not answer
    /// within two.
    ShareReturned,
    /// A waiting share was dropped because its item left the phases that take shares.
    ShareDropped,
    /// A run of a task that is not its team's coordinator was refused or stopped because the task is in no open round.
    RunOutsideRound,
    /// A run starts without a working commit guard, or the guard was skipped. The `reason` field says why
    /// (`disabled`, `no_binary` or `no_hooks`); `detail` carries a path or an error chain when there is one.
    CommitGuardOff,
    /// A run of a task made a commit or committed a file that would have been refused by the guard had it worked.
    /// The `commit` field is the commit's hash; `paths` lists the files of the commit that are test files.
    CommitGuardBypassed,
    /// A run's commit guard refused a merge that would have brought in a commit no part of `origin/<base>` has: the
    /// run of a team that publishes every item from its own branch. `merged` is the commit the merge would have
    /// brought in, `base` the branch that may be merged instead.
    CommitRefusedForeignMerge,
    /// A holder tried to commit a file of a step currently assigned to a worker.
    CommitRefusedWorkerStep,
    /// A run of the team wrote the answers of a checks questions file itself; they were not taken and the file was
    /// restored. The fields are `run`, `at` and `evidence`.
    QuestionsSelfAnswered,
    /// A run reported `STATUS: EXCLUDED` although the bus does not show its member as excluded, so it ended with no
    /// status. The fields are `task`, `run`, `role` and `bus_state`.
    ExcludedNotOnBus,
    /// A sandboxed run started with Landlock protections active. Fields: `task`, `run`, `mode`, `protections`.
    SandboxApplied,
    /// A strict split uses legacy grants because its CLI has no reader profile. Fields: task, cli, reason.
    StrictReaderSkipped,
    /// A configured reader executable could not be resolved for this run.
    ReaderProgramMissing,
    /// A sandboxed run could not start because the kernel or system lacks the required Landlock level. Fields: `task`,
    /// `mode`, `reason`.
    SandboxUnavailable,
    /// `<common>/packed-refs` could not be relocated into `<common>/packed-refs.d/` before starting a sandboxed run;
    /// the run proceeds anyway. Fields: `task`, `run`, `common`, `reason` (`busy`, `unexpected`, `io_error`,
    /// `task_failed`), and optionally `operation` and `error`.
    PackedRefsNotRelocated,
    /// A sandboxed run changed protected CLI settings and the changes were undone. Fields: `task`, `run`,
    /// `agent`, `files`.
    CliSettingsChanged,
    /// A base cache differed from the server and was repaired. Fields: `repo`, `base`, `found`, `remote`, `task`.
    BaseRefMoved,
    /// The captured gate summary does not match the judged commit's runnable test count.
    TestCensusMismatch,
    /// A member reported DONE again at a tip its coordinator was already told of; no notice was sent.
    /// Fields: `team`, `task`, `item`, `head`.
    MemberFinishedRepeat,
    /// One step of the daemon's owner took longer than ten seconds, and requests waited for it. Fields: `step` (the
    /// step's name, such as `tick` or `request`), `command` (requests only: the protocol name, such as `status`),
    /// `seconds`.
    OwnerBusy,
    /// Per-run cgroup resource limits were set up at daemon start. Fields: `base`, `limits`.
    RunLimitsApplied,
    /// Per-run cgroup resource limits could not be set up at daemon start; runs start without limits.
    /// Fields: `limits`, `reason`.
    RunLimitsNotApplied,
    /// Creating, tearing down, or updating status/marker files for a run's cgroup failed; logged without changing
    /// the run's result on teardown. Fields: `error`, and where applicable `task`, `run`, `path`.
    RunCgroupFailed,
    /// A rules directory entry that is not a `.toml` file was ignored, or an agent stage check cannot be asked because
    /// it names no checklist or because its checklist was not read at start. Fields: `path` for an ignored entry;
    /// `team`, `task`, `check` and, when the check names one, `checklist` for an agent stage check.
    RulesEntryIgnored,
    /// A stage check finished and its result was recorded. Fields: `team`, `task`, `stage`, `check`, `commit`,
    /// `outcome`, `exit_code` (when failed), `log`. Emitted at info for `passed` and warn otherwise.
    StageCheckFinished,
    /// A device of a `[resources.NAME]` rules entry is missing at the daemon's start; the resource is unusable until
    /// the path exists. Fields: `resource`, `path`.
    ResourceDeviceMissing,
    /// A caller got a shared resource's lock and its command started. Fields: `resource`, `task`, `command`.
    ResourceAcquired,
    /// A shared resource's lock was freed when its command ended. Fields: `resource`, `task`, `held_seconds`.
    ResourceReleased,
    /// A caller waited for a shared resource's lock longer than its `wait_minutes` and was refused. Fields:
    /// `resource`, `task`, `wait_minutes`.
    ResourceWaitRefused,
    /// A supervisor's request arrived on `supervisor.sock`, or one was refused there. Fields: `command`,
    /// `outcome`, and `name` when the request carried a configured supervisor's credential.
    SupervisorRequested,
}

impl Keyword for LogEvent {
    const WHAT: &'static str = "log event";
}

impl LogEvent {
    /// Every [`LogEvent`] in declaration order.
    pub const ALL: &'static [Self] = <Self as strum::VariantArray>::VARIANTS;

    /// The `snake_case` name of this event.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        self.into()
    }

    /// The severity level of this event.
    #[must_use]
    #[expect(
        clippy::too_many_lines,
        reason = "the exhaustive event-to-level catalog stays together"
    )]
    pub const fn level(self) -> LogLevel {
        match self {
            Self::StateSaveFailed
            | Self::ConfigurationNameMissing
            | Self::DaemonPanicked
            | Self::DaemonTaskFailed
            | Self::TeamNotStarted
            | Self::NotificationFailed
            | Self::SandboxUnavailable
            | Self::CliSettingsChanged
            | Self::BusHostFailed => LogLevel::Error,
            Self::StrictReaderSkipped
            | Self::ReaderProgramMissing
            | Self::RoundNothingWoken
            | Self::CliOutputUnreadable
            | Self::RunEndedWithoutStatus
            | Self::RunNoToolFailed
            | Self::RunHung
            | Self::RunQuotaExhausted
            | Self::RunRateLimited
            | Self::BusDown
            | Self::GitCallFailed
            | Self::GitBoundaryRefused
            | Self::GithubCallFailed
            | Self::GithubStepWaiting
            | Self::GateCannotStart
            | Self::GatePlanUnreadable
            | Self::TestCensusMismatch
            | Self::GateTimedOut
            | Self::GateLockWaitExpired
            | Self::GateDirtyTree
            | Self::GateLogCopyFailed
            | Self::GateTriageNotAsked
            | Self::QuestionsFileInvalid
            | Self::RestartCorrected
            | Self::WorkerRequestDamaged
            | Self::SnapshotFailed
            | Self::SnapshotLarge
            | Self::RequestRefused
            | Self::ControlRefused
            | Self::DeliveryClosed
            | Self::WorktreeSwitchRefused
            | Self::PublishOffBranch
            | Self::PublishForeignCommits
            | Self::InvestigationUndelivered
            | Self::InvestigationKindUnknown
            | Self::SplitRefusedSolo
            | Self::PlanUnreadableTold
            | Self::ItemlessWorkUnpublished
            | Self::CoordinatorWorkUnpublished
            | Self::CheckpointFailed
            | Self::FindingsUnavailable
            | Self::HistoryRecordIncomplete
            | Self::CommitGuardOff
            | Self::CommitGuardBypassed
            | Self::CommitRefusedForeignMerge
            | Self::CommitRefusedWorkerStep
            | Self::QuestionsSelfAnswered
            | Self::ExcludedNotOnBus
            | Self::MergeBaseGateFailed
            | Self::WorkerStepsUnread
            | Self::ShareReturned
            | Self::SerenaReminderRefused
            | Self::PackedRefsNotRelocated
            | Self::BaseRefMoved
            | Self::AcceptanceCopyUnread
            | Self::OwnerBusy
            | Self::PlanCheckNotJudged
            | Self::RunLimitsNotApplied
            | Self::RunCgroupFailed
            | Self::RulesEntryIgnored
            | Self::StageCheckFinished
            | Self::ResourceDeviceMissing
            | Self::ResourceWaitRefused => LogLevel::Warn,
            Self::PublishSkipped
            | Self::TeamChanged
            | Self::MembersTraded
            | Self::FindingsShown
            | Self::RunNoToolRetry
            | Self::MemberFinishedRepeat
            | Self::TeamRemoved
            | Self::RoundChanged
            | Self::ItemPhaseChanged
            | Self::TaskStatusChanged
            | Self::ResourceAcquired
            | Self::ResourceReleased
            | Self::GateStarted
            | Self::GateFinished
            | Self::GateDropped
            | Self::RunStarted
            | Self::RunEnded
            | Self::TaskWaitsForAgent
            | Self::DaemonStarted
            | Self::DaemonOutageRecorded
            | Self::RecordsMoved
            | Self::DaemonStopRequested
            | Self::DaemonStopped
            | Self::RequestDelegated
            | Self::QuestionsAnswered
            | Self::ControlUsed
            | Self::ShareGiven
            | Self::ShareReminded
            | Self::ShareDropped
            | Self::RunOutsideRound
            | Self::SerenaReminded
            | Self::ChecksDecided
            | Self::PlanCheckLockBusy
            | Self::GithubStepResumed
            | Self::ReviewsRequested
            | Self::SecurityCheckStarted
            | Self::SecurityCheckSkipped
            | Self::SecurityCheckEnded
            | Self::ReviewReportLate
            | Self::NotificationSent
            | Self::QuestionsFileOpened
            | Self::BuildDirectoryRemoved
            | Self::VerifyCheckoutRemoved
            | Self::CommitReminded
            | Self::CommitFollowed
            | Self::WorkerRequestReturned
            | Self::WorkerRequestRequeued
            | Self::PlanSeeded
            | Self::WorkerStepGiven
            | Self::WorkerStepWaiting
            | Self::WorkerStepHandedBack
            | Self::WorkerResultRated
            | Self::WorkerWaitReturned
            | Self::WorkerRequestEnded
            | Self::WorkerDeprioritised
            | Self::WorkerRestored
            | Self::GateTriageAsked
            | Self::ReviewChecklistAsked
            | Self::ReviewChecklistEnded
            | Self::WorktreeSwitched
            | Self::ContextReminded
            | Self::CommitCut
            | Self::TaskHandedOver
            | Self::TaskAgentChanged
            | Self::InvestigationStarted
            | Self::MergeConflictInvestigated
            | Self::MergeQueueNext
            | Self::MergeBaseUpdated
            | Self::ReleaseCommitMade
            | Self::ReleaseConflictResolved
            | Self::InvestigationAnswered
            | Self::InvestigationRequeued
            | Self::InvestigationFailed
            | Self::TaskWaitForFreeAgent
            | Self::ShiftNoFreeAgent
            | Self::SandboxApplied
            | Self::RunLimitsApplied
            | Self::SupervisorRequested => LogLevel::Info,
            Self::DecisionTaken | Self::OutsideCallCompleted | Self::PeerGone => LogLevel::Debug,
        }
    }

    /// The level a record of this event carries for `fields`.
    ///
    /// A `stage_check_finished` record is `info` when its `outcome` is `passed` and `warn` otherwise; every other
    /// event keeps its fixed [`LogEvent::level`].
    #[must_use]
    pub fn level_for(self, fields: &BTreeMap<String, serde_json::Value>) -> LogLevel {
        match self {
            Self::StageCheckFinished => match fields.get("outcome").and_then(serde_json::Value::as_str) {
                Some(outcome) if outcome == StageCheckOutcome::Passed.as_str() => LogLevel::Info,
                _ => LogLevel::Warn,
            },
            _ => self.level(),
        }
    }
}

impl TryFrom<String> for LogEvent {
    type Error = UnknownKeyword;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        text.parse()
    }
}

/// The team and open rounds a daemon log entry belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogTeamScope {
    /// The team.
    team: TeamId,
    /// The open rounds of the team in strictly ascending order, without duplicates.
    rounds: Vec<RoundId>,
}

impl LogTeamScope {
    /// Builds a team scope, sorting and deduplicating `rounds`.
    #[must_use]
    pub fn new(team: TeamId, rounds: impl IntoIterator<Item = RoundId>) -> Self {
        let mut rounds: Vec<RoundId> = rounds.into_iter().collect();
        rounds.sort();
        rounds.dedup();
        Self { team, rounds }
    }

    /// Builds a team scope from `rounds` that must already be strictly ascending.
    ///
    /// # Errors
    /// [`InvalidLogEntry::UnsortedRounds`] if `rounds` is not strictly ascending.
    pub fn from_sorted(team: TeamId, rounds: Vec<RoundId>) -> Result<Self, InvalidLogEntry> {
        if !rounds.windows(2).all(|pair| {
            matches!(
                (pair.first(), pair.get(1)),
                (Some(left), Some(right)) if left < right
            )
        }) {
            return Err(InvalidLogEntry::UnsortedRounds);
        }
        Ok(Self { team, rounds })
    }

    getter!("The team.", pub const fn team(&self) -> &TeamId = &self.team);
    getter!("The open rounds of the team in strictly ascending order.", pub fn rounds(&self) -> &[RoundId] = &self.rounds);
}

/// The task and optional run a daemon log entry belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogTaskScope {
    /// The task.
    task: TaskId,
    /// The run of the task, when the entry occurred inside a run.
    run: Option<RunId>,
}

impl LogTaskScope {
    /// Builds a task scope for `task` and optional `run`.
    #[must_use]
    pub const fn new(task: TaskId, run: Option<RunId>) -> Self {
        Self { task, run }
    }

    getter!("The task.", pub const fn task(&self) -> &TaskId = &self.task);
    getter!("The run of the task, if any.", pub const fn run(&self) -> Option<&RunId> = self.run.as_ref());
}

/// One daemon log event as captured by the tracing layer before it is written to `history.db`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogRecord {
    /// When the event occurred.
    pub at: Timestamp,
    /// The Rust module path (`target`) that emitted the event.
    pub module: String,
    /// The fixed event kind.
    pub event: LogEvent,
    /// The team and open rounds from enclosing spans, if any.
    pub team: Option<LogTeamScope>,
    /// The task and run from enclosing spans, if any.
    pub task: Option<LogTaskScope>,
    /// The human-readable message of the event.
    pub message: String,
    /// The structured fields of the event, sorted by key.
    pub fields: BTreeMap<String, serde_json::Value>,
    /// Which of `message` or `fields` were cut at [`MaxTextBytes`].
    pub cut: Cut,
}

impl LogRecord {
    /// The severity level of this event with its fields.
    #[must_use]
    pub fn level(&self) -> LogLevel {
        self.event.level_for(&self.fields)
    }

    /// The team of this record, if any.
    #[must_use]
    pub fn team_id(&self) -> Option<&TeamId> {
        self.team.as_ref().map(LogTeamScope::team)
    }

    /// The open rounds of this record's team, or empty when not in a round.
    #[must_use]
    pub fn rounds(&self) -> &[RoundId] {
        self.team.as_ref().map_or(&[], LogTeamScope::rounds)
    }

    /// The task of this record, if any.
    #[must_use]
    pub fn task_id(&self) -> Option<&TaskId> {
        self.task.as_ref().map(LogTaskScope::task)
    }

    /// The run of this record, if any.
    #[must_use]
    pub fn run_id(&self) -> Option<&RunId> {
        self.task.as_ref().and_then(LogTaskScope::run)
    }

    /// Cuts `message` and `fields` to fit within `limit` and marks any truncated field in `self.cut`.
    #[must_use]
    pub fn keep(mut self, limit: MaxTextBytes) -> Self {
        self.message = self.cut.keep("message", &self.message, limit);
        let max = usize::try_from(limit.get()).unwrap_or(usize::MAX);
        let serialized_len = serde_json::to_string(&self.fields).map_or(usize::MAX, |text| text.len());
        if serialized_len > max {
            let mut replacement = BTreeMap::new();
            replacement.insert("truncated".to_owned(), serde_json::Value::Bool(true));
            self.fields = replacement;
            self.cut.mark("fields");
        }
        self
    }

    /// Whether `self` and `other` are the same warning in the same scope and may be coalesced into one row.
    #[must_use]
    pub fn same_warning(&self, other: &Self) -> bool {
        self.level() == LogLevel::Warn
            && other.level() == LogLevel::Warn
            && self.event == other.event
            && self.team == other.team
            && self.task == other.task
            && self.message == other.message
            && self.fields == other.fields
    }
}

/// Why a stored row of `daemon_logs` / `daemon_log_rounds` is not a valid [`LogEntry`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum InvalidLogEntry {
    /// The stored `level` column is not a level of [`LogEvent`] for its fields.
    #[error("log event {event} cannot have level {level}")]
    LevelMismatch {
        /// The stored event.
        event: LogEvent,
        /// The stored level that disagrees with `event`.
        level: LogLevel,
    },
    /// A non-warning row has `count > 1`.
    #[error("log event {event} has count {count}: only warn entries may repeat")]
    NonWarnRepeated {
        /// The stored event.
        event: LogEvent,
        /// The stored count.
        count: NonZeroU64,
    },
    /// `first_at` is later than `at`.
    #[error("log entry has first_at {first_at} after at {at}")]
    FirstAfterLast {
        /// When the entry first occurred.
        first_at: Timestamp,
        /// When the entry last occurred.
        at: Timestamp,
    },
    /// A `run` number is present without a `task`.
    #[error("log entry has run {run} without a task")]
    RunWithoutTask {
        /// The run number without a task.
        run: RunId,
    },
    /// One or more `rounds` are present without a `team`.
    #[error("log entry has rounds without a team")]
    RoundsWithoutTeam,
    /// The rounds linked to the entry are not strictly ascending.
    #[error("log entry rounds are not strictly ascending")]
    UnsortedRounds,
    /// The `cut` column names a field that log entries never cut.
    #[error(transparent)]
    Cut(#[from] UnknownCutField),
}

/// The raw columns of a stored `daemon_logs` row and its `daemon_log_rounds` rows, before validation into [`LogEntry`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogEntryParts {
    /// The row's primary key (`id`).
    pub id: i64,
    /// When the entry was first recorded.
    pub first_at: Timestamp,
    /// When the entry was most recently recorded.
    pub at: Timestamp,
    /// The stored `level` column.
    pub level: LogLevel,
    /// The stored `module` column.
    pub module: String,
    /// The stored `event` column.
    pub event: LogEvent,
    /// The stored `team` column, if any.
    pub team: Option<TeamId>,
    /// The rounds linked in `daemon_log_rounds`, in row order.
    pub rounds: Vec<RoundId>,
    /// The stored `task` column, if any.
    pub task: Option<TaskId>,
    /// The stored `run` column, if any.
    pub run: Option<RunId>,
    /// The stored `message` column.
    pub message: String,
    /// The parsed JSON object from the `fields` column.
    pub fields: BTreeMap<String, serde_json::Value>,
    /// The stored repetition `count`.
    pub count: NonZeroU64,
    /// The raw `cut` column text.
    pub cut: String,
}

/// A validated row of `daemon_logs` and its `daemon_log_rounds` links read from `history.db`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogEntry {
    /// The row's primary key (`id`).
    id: i64,
    /// When the entry was first recorded.
    first_at: Timestamp,
    /// When the entry was most recently recorded.
    at: Timestamp,
    /// The Rust module path that emitted the event.
    module: String,
    /// The severity level stored for this entry.
    level: LogLevel,
    /// The fixed event kind.
    event: LogEvent,
    /// The team and open rounds, if any.
    team: Option<LogTeamScope>,
    /// The task and run, if any.
    task: Option<LogTaskScope>,
    /// The human-readable message.
    message: String,
    /// The structured fields of the event.
    fields: BTreeMap<String, serde_json::Value>,
    /// How many times this entry was recorded (`1` for non-warnings, `>= 1` for coalesced warnings).
    count: NonZeroU64,
    /// Which of `message` or `fields` were cut.
    cut: Cut,
}

impl LogEntry {
    /// Validates `parts` into a [`LogEntry`].
    ///
    /// # Errors
    /// [`InvalidLogEntry`] if any invariant of `daemon_logs` or `daemon_log_rounds` is violated.
    pub fn try_new(parts: LogEntryParts) -> Result<Self, InvalidLogEntry> {
        let LogEntryParts {
            id,
            first_at,
            at,
            level,
            module,
            event,
            team,
            rounds,
            task,
            run,
            message,
            fields,
            count,
            cut,
        } = parts;
        let cut = Cut::parse(&cut, KNOWN_LOG_CUT_FIELDS)?;
        let level_ok = if event == LogEvent::StageCheckFinished && cut.has("fields") {
            matches!(level, LogLevel::Info | LogLevel::Warn)
        } else {
            level == event.level_for(&fields)
        };
        if !level_ok {
            return Err(InvalidLogEntry::LevelMismatch { event, level });
        }
        if count.get() > 1 && level != LogLevel::Warn {
            return Err(InvalidLogEntry::NonWarnRepeated { event, count });
        }
        if first_at > at {
            return Err(InvalidLogEntry::FirstAfterLast { first_at, at });
        }
        let team = match (team, rounds.is_empty()) {
            (Some(team), _) => Some(LogTeamScope::from_sorted(team, rounds)?),
            (None, true) => None,
            (None, false) => return Err(InvalidLogEntry::RoundsWithoutTeam),
        };
        let task = match (task, run) {
            (Some(task), run) => Some(LogTaskScope::new(task, run)),
            (None, None) => None,
            (None, Some(run)) => return Err(InvalidLogEntry::RunWithoutTask { run }),
        };
        Ok(Self {
            id,
            first_at,
            at,
            module,
            level,
            event,
            team,
            task,
            message,
            fields,
            count,
            cut,
        })
    }

    getter!("The row's primary key (`id`).", pub const fn id(&self) -> i64 = self.id);
    getter!("When the entry was first recorded.", pub const fn first_at(&self) -> Timestamp = self.first_at);
    getter!("When the entry was most recently recorded.", pub const fn at(&self) -> Timestamp = self.at);
    getter!("The severity level of this entry.", pub const fn level(&self) -> LogLevel = self.level);
    getter!("The Rust module path that emitted the event.", pub fn module(&self) -> &str = &self.module);
    getter!("The fixed event kind.", pub const fn event(&self) -> LogEvent = self.event);
    getter!("The team and open rounds, if any.", pub const fn team_scope(&self) -> Option<&LogTeamScope> = self.team.as_ref());
    getter!("The team, if any.", pub fn team(&self) -> Option<&TeamId> = self.team.as_ref().map(LogTeamScope::team));
    getter!("The open rounds of the team, or empty when not in a round.", pub fn rounds(&self) -> &[RoundId] = self.team.as_ref().map_or(&[], LogTeamScope::rounds));
    getter!("The task and run, if any.", pub const fn task_scope(&self) -> Option<&LogTaskScope> = self.task.as_ref());
    getter!("The task, if any.", pub fn task(&self) -> Option<&TaskId> = self.task.as_ref().map(LogTaskScope::task));
    getter!("The run, if any.", pub fn run(&self) -> Option<&RunId> = self.task.as_ref().and_then(LogTaskScope::run));
    getter!("The human-readable message.", pub fn message(&self) -> &str = &self.message);
    getter!("The structured fields of the event.", pub const fn fields(&self) -> &BTreeMap<String, serde_json::Value> = &self.fields);
    getter!("How many times this entry was recorded.", pub const fn count(&self) -> NonZeroU64 = self.count);
    getter!("Which of `message` or `fields` were cut.", pub const fn cut(&self) -> &Cut = &self.cut);
}

/// One row of the daemon's log as the protocol carries it and `agent log` prints it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistoryRow {
    /// The row's primary key (`id`).
    pub id: i64,
    /// When the entry was first recorded.
    pub first_at: Timestamp,
    /// When the entry was most recently recorded.
    pub at: Timestamp,
    /// The severity level stored for this entry.
    pub level: LogLevel,
    /// The fixed event kind.
    pub event: LogEvent,
    /// The Rust module path that emitted the event.
    pub module: String,
    /// The team and open rounds, if any.
    pub team: Option<TeamId>,
    /// The open rounds of the team, in ascending order.
    pub rounds: Vec<RoundId>,
    /// The task, if any.
    pub task: Option<TaskId>,
    /// The run, if any.
    pub run: Option<RunId>,
    /// The human-readable message.
    pub message: String,
    /// The structured fields of the event.
    pub fields: BTreeMap<String, serde_json::Value>,
    /// How many times this entry was recorded.
    pub count: NonZeroU64,
    /// Which of `message` or `fields` were cut, as the database text writes them.
    pub cut: String,
}

impl From<&LogEntry> for HistoryRow {
    fn from(entry: &LogEntry) -> Self {
        Self {
            id: entry.id,
            first_at: entry.first_at,
            at: entry.at,
            level: entry.level,
            event: entry.event,
            module: entry.module.clone(),
            team: entry.team().cloned(),
            rounds: entry.rounds().to_vec(),
            task: entry.task().cloned(),
            run: entry.run().cloned(),
            message: entry.message.clone(),
            fields: entry.fields.clone(),
            count: entry.count,
            cut: entry.cut.to_string(),
        }
    }
}

impl HistoryRow {
    /// Validates this row back into a [`LogEntry`].
    ///
    /// # Errors
    /// [`InvalidLogEntry`] when the row breaks an invariant of `daemon_logs`.
    pub fn into_entry(self) -> Result<LogEntry, InvalidLogEntry> {
        LogEntry::try_new(LogEntryParts {
            id: self.id,
            first_at: self.first_at,
            at: self.at,
            level: self.level,
            module: self.module,
            event: self.event,
            team: self.team,
            rounds: self.rounds,
            task: self.task,
            run: self.run,
            message: self.message,
            fields: self.fields,
            count: self.count,
            cut: self.cut,
        })
    }
}

/// The single subject printed by a scoped history query.
#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::Display, strum::EnumString, strum::VariantNames)]
#[strum(parse_err_ty = UnknownKeyword, parse_err_fn = UnknownKeyword::of::<LogView>)]
pub enum LogView {
    /// Tasks with the latest recorded run status.
    #[strum(serialize = "tasks")]
    Tasks,
    /// Participants and how they were chosen.
    #[strum(serialize = "agents")]
    Agents,
    /// Worktree paths, branches and recorded heads.
    #[strum(serialize = "worktrees")]
    Worktrees,
    /// Run starts.
    #[strum(serialize = "runs")]
    Runs,
    /// Whole recorded prompts.
    #[strum(serialize = "prompts")]
    Prompts,
    /// Recorded changes.
    #[strum(serialize = "changes")]
    Changes,
    /// Review requests and reports.
    #[strum(serialize = "reviews")]
    Reviews,
    /// Availability of token accounting.
    #[strum(serialize = "usage")]
    Usage,
    /// Outside calls (git, agentbus, GitHub) of the round's tasks, oldest first.
    #[strum(serialize = "calls")]
    Calls,
    /// Daemon log rows.
    #[strum(serialize = "log")]
    Log,
}

/// Why the commit guard of a run was not working at the start of the run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuardOff {
    /// The repository's `commit_guard` configuration is off.
    Disabled,
    /// The `agent` binary was not found at the expected path or is not executable.
    NoBinary,
    /// The hooks directory of the run could not be created.
    NoHooks,
}

impl GuardOff {
    /// The `snake_case` name of this reason.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::NoBinary => "no_binary",
            Self::NoHooks => "no_hooks",
        }
    }
}

impl Keyword for LogView {
    const WHAT: &'static str = "history view";
}
