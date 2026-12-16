//! `agentbus` as a library: the commands the daemon uses, with typed arguments, typed results and typed errors.
//!
//! `agentbus` (Go, `agentbus/`) owns the shared bus: the teams, their board, the queue of requests for workers, the
//! checkpoints and the messages, all in one directory under a lock. The daemon does not read those files — except the
//! message log and the read cursors, read-only, for the messages that wake an agent and those a session has not read
//! (`latest`, `unread`); it runs
//! `agentbus` subcommands — one process per call, with an argument vector and never a shell — and reads what they
//! print. An exit status says why a command failed (see [`FailureClass`]), and the daemon acts on the class, not on
//! the message, except for the delegation causes exposed by [`DelegateRefusal`].
//!
//! One [`AgentBus`] is one bus: the `AGENTS_HOME` it runs under, whose `bus/` directory holds the state. Nothing
//! else of the environment decides where the bus is.
//!
//! What a command prints is a format of Go code. The readers here accept exactly what the commands of this
//! repository print; an output they do not recognise is [`AgentBusError::Unexpected`], never a guess.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::num::{NonZeroU32, NonZeroU64, NonZeroUsize};
use std::path::PathBuf;
use std::str::FromStr;
use std::string::FromUtf8Error;
use std::time::Duration;

use agent_core::config::{AbsolutePath, Program, RepoName};
use agent_core::ids::{AgentName, BranchName, ItemId, RunId, TaskId, TeamId};
use agent_core::kinds::{Keyword, UnknownKeyword};
use agent_core::repo_path::RepoPath;
use agent_core::state::PrNumber;
use serde::de::Error as _;
use serde::{Deserialize, Deserializer};
use serde_json::json;
use tracing::Instrument;

mod findings;
mod human;
mod investigations;
mod latest;
mod unread;

pub use human::{HumanMessage, HumanMessages, HumanMessagesError, log_end, messages_to_human};
pub use investigations::{InvTransition, Investigation, InvestigationKind, InvestigationStatus};
pub use latest::{LatestMessageError, MessageNote};
pub use unread::{
    Completeness, MAX_MESSAGES, MAX_TEXT_CHARS, Reader, Said, UnreadMessage, UnreadMessages, UnreadMessagesError,
};

use crate::process::{CaptureError, CaptureLimits, Captured, ExitReport, PartialOutput, capture_feeding};

/// How long one command may run before its process group is killed. A command waits for the bus lock, which others
/// hold for the length of one operation.
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);

/// How many bytes of the output of a command are read; a team with a long board is far below it.
const MAX_OUTPUT_BYTES: u64 = 8 << 20;

/// How many characters of what a command printed an error keeps.
const MAX_DIAGNOSTIC_CHARS: usize = 2048;

/// The longest field name of an event, in bytes.
const MAX_FIELD_NAME_LEN: usize = 64;

/// Execution identity that fences a request's result from earlier workers.
#[derive(Debug, Clone, Copy)]
pub struct RequestOwner<'a> {
    /// Serving worker.
    pub worker: &'a AgentName,
    /// Task in which the execution runs.
    pub task: &'a TaskId,
    /// Unique execution identifier.
    pub run: &'a RunId,
}

/// Terminal result accepted by the atomic settlement operation.
#[derive(Debug, Clone, Copy)]
pub enum RequestResult {
    /// Checked or reported success.
    Done,
    /// The request returned to its requester.
    Failed,
    /// The worker could not resolve the request.
    Unclear,
}

/// One ownership-checked change; final notices accompany settlement atomically.
#[derive(Debug, Clone, Copy)]
pub enum OwnedChange<'a> {
    /// Bind a newly claimed request to an execution.
    Start,
    /// Release the current execution for a wrong-result retry.
    Retry,
    /// Settle and publish exactly one final notice.
    Settle {
        /// Terminal request result.
        result: RequestResult,
        /// Result retained on the request.
        summary: &'a str,
        /// Catalog-rendered final requester notice.
        notice: &'a str,
    },
}

/// Whether an ownership-checked operation changed state, repeated it, or lost ownership.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OwnedOutcome {
    /// Current owner changed the request.
    Applied,
    /// This execution already performed the operation.
    Replay,
    /// A different execution owns the request; its result must be dropped.
    Stale,
}

/// Which `agentbus` subcommand was run, for an error. The text is the subcommand's name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::Display)]
#[strum(serialize_all = "kebab-case")]
pub enum BusCommand {
    /// `team-create`.
    TeamCreate,
    /// `team-get`.
    TeamGet,
    /// `team-set`.
    TeamSet,
    /// `team-done`.
    TeamDone,
    /// `board-add`.
    BoardAdd,
    /// `board-dump`.
    BoardDump,
    /// `board-claim`.
    BoardClaim,
    /// `board-release-agent`.
    BoardReleaseAgent,
    /// `delegate`.
    Delegate,
    /// `helper-next`.
    HelperNext,
    /// `helper-set`.
    HelperSet,
    /// `helper-rate`.
    HelperRate,
    /// `helper-owned`.
    HelperOwned,
    /// `helper-get`.
    HelperGet,
    /// `helper-dump`.
    HelperDump,
    /// `helper-list`.
    HelperList,
    /// `checkpoint-get`.
    CheckpointGet,
    /// `send`.
    Send,
    /// `status`.
    Status,
    /// Open repository findings.
    Findings,
    /// `inv-add`.
    InvAdd,
    /// `inv-next`.
    InvNext,
    /// `inv-set`.
    InvSet,
    /// `inv-get`.
    InvGet,
    /// `inv-list`.
    InvList,
    /// `team-add`.
    TeamAdd,
    /// `team-replace`.
    TeamReplace,
    /// `team-trade`.
    TeamTrade,
    /// `claim-lead`.
    ClaimLead,
}

/// Why `agentbus` failed, by its exit status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::Display)]
pub enum FailureClass {
    /// 2: an argument is missing or has an invalid value.
    InvalidArgument,
    /// 3: the team, member, board item or request does not exist.
    NotFound,
    /// 4: the operation is for a member of a team and the caller is in none.
    NotInTeam,
    /// 5: the caller's role or tier does not allow it.
    Permission,
    /// 6: it was done already, or the object is taken by someone else.
    Conflict,
    /// 7: the object exists but its state does not allow the operation.
    InvalidState,
    /// 8: reading or writing the bus directory failed.
    Storage,
    /// 9: a tool that does not exist.
    UnknownTool,
    /// 10: a process `agentbus` started failed.
    Process,
    /// Any other status, `1` included: not a class `agentbus` gives.
    Unclassified,
}

impl FailureClass {
    /// The class of the exit status `code`.
    #[must_use]
    pub fn from_exit_code(code: i32) -> Self {
        match code {
            2 => Self::InvalidArgument,
            3 => Self::NotFound,
            4 => Self::NotInTeam,
            5 => Self::Permission,
            6 => Self::Conflict,
            7 => Self::InvalidState,
            8 => Self::Storage,
            9 => Self::UnknownTool,
            10 => Self::Process,
            _ => Self::Unclassified,
        }
    }
}

/// A delegation refusal the daemon can act on while retaining the original error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DelegateRefusal {
    /// No worker can take this step now.
    NoFreeWorker,
    /// Earlier results of this task need feedback first.
    UnratedResult,
    /// The step is out already to an unfinished request of the same task (#704).
    StepOut,
    /// Another refusal, with the bus's diagnostic preserved.
    Other(String),
}

impl DelegateRefusal {
    /// Classifies a failed delegation using its exit class and standard error.
    #[must_use]
    pub fn from_failure(class: FailureClass, message: &str) -> Self {
        if class == FailureClass::InvalidState {
            if message.starts_with("delegate: no worker of your team is free now:")
                || message.starts_with("delegate: no worker of the pool is free now:")
            {
                return Self::NoFreeWorker;
            }
            if message.starts_with("delegate: first rate your task's worker results — ") {
                return Self::UnratedResult;
            }
        }
        if class == FailureClass::Conflict && message.starts_with("delegate: step ") && message.contains(" already: ") {
            return Self::StepOut;
        }
        Self::Other(message.to_owned())
    }
}

/// Why a command of `agentbus` failed.
#[derive(Debug, thiserror::Error)]
pub enum AgentBusError {
    /// The process could not be started, could not be read or waited for, or ran over its time and was killed.
    #[error("cannot run agentbus {command}")]
    Run {
        /// The command.
        command: BusCommand,
        /// What went wrong; [`CaptureError::Timeout`] for a command over its time.
        source: CaptureError,
    },
    /// The command ended with a failure status.
    #[error("agentbus {command} failed with status {exit_code} ({class}): {message}")]
    Failed {
        /// The command.
        command: BusCommand,
        /// The exit status.
        exit_code: i32,
        /// What the status means.
        class: FailureClass,
        /// What `agentbus` said on its standard error, bounded.
        message: String,
    },
    /// A signal ended the process.
    #[error("agentbus {command} was ended by the signal {signal}")]
    Killed {
        /// The command.
        command: BusCommand,
        /// The signal number.
        signal: i32,
    },
    /// The command printed more than the limit.
    #[error("agentbus {command} printed more than {limit} bytes")]
    OutputTooLong {
        /// The command.
        command: BusCommand,
        /// The limit, in bytes.
        limit: u64,
    },
    /// The output is not UTF-8.
    #[error("agentbus {command} printed text that is not UTF-8")]
    NotUtf8 {
        /// The command.
        command: BusCommand,
        /// Where the text goes wrong.
        source: FromUtf8Error,
    },
    /// The output is not the JSON that was expected.
    #[error("agentbus {command} printed JSON that is not what was expected")]
    Decode {
        /// The command.
        command: BusCommand,
        /// What the decoder said.
        source: serde_json::Error,
    },
    /// A finding has an invalid addition time.
    #[error("agentbus findings returned an invalid time for {id}")]
    FindingTime {
        /// Finding with the invalid timestamp.
        id: agent_core::decide::findings::FindingId,
        /// Timestamp parsing failure.
        source: agent_core::local_time::TypedTimeError,
    },
    /// The output is not in the format of the command.
    #[error("agentbus {command} printed something unexpected: {output:?}")]
    Unexpected {
        /// The command.
        command: BusCommand,
        /// What it printed, bounded.
        output: String,
        /// Why decoding failed, when a typed decode was attempted on valid JSON.
        #[source]
        source: Option<serde_json::Error>,
    },
}

impl AgentBusError {
    /// The refusal of a failed delegation; transport and decoding errors have no refusal.
    #[must_use]
    pub fn delegate_refusal(&self) -> Option<DelegateRefusal> {
        match self {
            Self::Failed {
                command: BusCommand::Delegate,
                class,
                message,
                ..
            } => Some(DelegateRefusal::from_failure(*class, message)),
            Self::Failed { .. }
            | Self::Run { .. }
            | Self::Killed { .. }
            | Self::OutputTooLong { .. }
            | Self::NotUtf8 { .. }
            | Self::FindingTime { .. }
            | Self::Decode { .. }
            | Self::Unexpected { .. } => None,
        }
    }

    /// The class of the failure, when the command ended with a failure status.
    #[must_use]
    pub fn class(&self) -> Option<FailureClass> {
        match self {
            Self::Failed { class, .. } => Some(*class),
            Self::Run { .. }
            | Self::Killed { .. }
            | Self::OutputTooLong { .. }
            | Self::NotUtf8 { .. }
            | Self::FindingTime { .. }
            | Self::Decode { .. }
            | Self::Unexpected { .. } => None,
        }
    }
}

/// The model tier of a team member on the bus.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Hash,
    PartialOrd,
    Ord,
    serde::Serialize,
    serde::Deserialize,
    strum::Display,
    strum::EnumString,
    strum::IntoStaticStr,
    strum::VariantNames,
)]
#[serde(try_from = "String", into = "&'static str")]
#[strum(serialize_all = "snake_case", parse_err_ty = UnknownKeyword, parse_err_fn = UnknownKeyword::of::<BusTier>)]
pub enum BusTier {
    /// Does the real work, may coordinate and delegate.
    Normal,
    /// A cheap model: easy board items and delegated requests only.
    Worker,
}

impl Keyword for BusTier {
    const WHAT: &'static str = "bus tier";
}

impl TryFrom<String> for BusTier {
    type Error = UnknownKeyword;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        text.parse()
    }
}

/// The state of a team member on the bus.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Hash,
    PartialOrd,
    Ord,
    serde::Serialize,
    serde::Deserialize,
    strum::Display,
    strum::EnumString,
    strum::IntoStaticStr,
    strum::VariantNames,
)]
#[serde(try_from = "String", into = "&'static str")]
#[strum(serialize_all = "snake_case", parse_err_ty = UnknownKeyword, parse_err_fn = UnknownKeyword::of::<MemberState>)]
pub enum MemberState {
    /// Its run is in progress.
    Active,
    /// It waits for messages or board items: no run, no tokens.
    Sleeping,
    /// A wake-up was triggered and its run is starting.
    Waking,
    /// Finished.
    Done,
    /// Out of the team.
    Excluded,
    /// Marked hung by the watchdog.
    Hung,
    /// Out of quota or stopped by the wake-loop guard: messages do not wake it.
    Paused,
    /// Stopped by the human.
    Stopped,
}

impl Keyword for MemberState {
    const WHAT: &'static str = "member state";
}

impl TryFrom<String> for MemberState {
    type Error = UnknownKeyword;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        text.parse()
    }
}

/// Who should take a board item.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Hash,
    PartialOrd,
    Ord,
    serde::Serialize,
    serde::Deserialize,
    strum::Display,
    strum::EnumString,
    strum::IntoStaticStr,
    strum::VariantNames,
)]
#[serde(try_from = "String", into = "&'static str")]
#[strum(serialize_all = "snake_case", parse_err_ty = UnknownKeyword, parse_err_fn = UnknownKeyword::of::<BoardLevel>)]
pub enum BoardLevel {
    /// Simple, mechanical work, for workers.
    Easy,
    /// Work that needs reasoning, for normal models.
    Normal,
}

impl Keyword for BoardLevel {
    const WHAT: &'static str = "board level";
}

impl TryFrom<String> for BoardLevel {
    type Error = UnknownKeyword;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        text.parse()
    }
}

/// Where a board item is in its life.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Hash,
    PartialOrd,
    Ord,
    serde::Serialize,
    serde::Deserialize,
    strum::Display,
    strum::EnumString,
    strum::IntoStaticStr,
    strum::VariantNames,
)]
#[serde(try_from = "String", into = "&'static str")]
#[strum(serialize_all = "snake_case", parse_err_ty = UnknownKeyword, parse_err_fn = UnknownKeyword::of::<BoardStatus>)]
pub enum BoardStatus {
    /// Waiting for someone to claim it.
    Todo,
    /// Someone is working on it.
    Claimed,
    /// Its result was submitted.
    Done,
}

impl Keyword for BoardStatus {
    const WHAT: &'static str = "board status";
}

impl TryFrom<String> for BoardStatus {
    type Error = UnknownKeyword;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        text.parse()
    }
}

/// Where a request for a worker is in its life.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Hash,
    PartialOrd,
    Ord,
    serde::Serialize,
    serde::Deserialize,
    strum::Display,
    strum::EnumString,
    strum::IntoStaticStr,
    strum::VariantNames,
)]
#[serde(try_from = "String", into = "&'static str")]
#[strum(serialize_all = "snake_case", parse_err_ty = UnknownKeyword, parse_err_fn = UnknownKeyword::of::<DelegationStatus>)]
pub enum DelegationStatus {
    /// Waiting for a free worker.
    Queued,
    /// Given to a worker, whose task is being created.
    Starting,
    /// The worker is working on it.
    Running,
    /// The result went to the requester.
    Done,
    /// The worker failed or hung, or the request was cancelled.
    Failed,
    /// The worker could not do it without answers, which went to the requester.
    Unclear,
}

impl Keyword for DelegationStatus {
    const WHAT: &'static str = "delegation status";
}

impl TryFrom<String> for DelegationStatus {
    type Error = UnknownKeyword;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        text.parse()
    }
}

/// The kind of an event the harness publishes to the team on the bus.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Hash,
    PartialOrd,
    Ord,
    serde::Serialize,
    serde::Deserialize,
    strum::Display,
    strum::EnumString,
    strum::IntoStaticStr,
    strum::VariantNames,
)]
#[serde(try_from = "String", into = "&'static str")]
#[strum(serialize_all = "snake_case", parse_err_ty = UnknownKeyword, parse_err_fn = UnknownKeyword::of::<NoticeKind>)]
pub enum NoticeKind {
    /// A member finished.
    MemberFinished,
    /// A member's run failed.
    MemberFailed,
    /// The human stopped a member.
    MemberStopped,
    /// A member's questions went to the coordinator.
    MemberQuestions,
    /// A member ended its turn without a status.
    MemberNoStatus,
    /// All members are asleep.
    TeamStuck,
    /// A worker was stopped by the watchdog.
    WorkerHung,
    /// A normal member was marked hung.
    AgentHung,
    /// The coordinator was marked hung.
    CoordinatorHung,
    /// A request for a worker finished.
    HelperResult,
    /// A request for a worker could not be started.
    HelperStartFailed,
    /// A member is paused until a given time.
    MemberPaused,
    /// A member is back after an absence.
    MemberBack,
    /// A member is out: its items are back on the board.
    MemberOut,
}

impl Keyword for NoticeKind {
    const WHAT: &'static str = "notice kind";
}

impl TryFrom<String> for NoticeKind {
    type Error = UnknownKeyword;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        text.parse()
    }
}

/// Why a text is not a [`BoardItemId`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{value:?} is not a board item ID: `B` and a number above 0, such as B12")]
pub struct InvalidBoardItemId {
    /// The refused text.
    pub value: String,
}

/// The ID of a board item: `B` and its number, such as `B12`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct BoardItemId(NonZeroU32);

impl BoardItemId {
    /// The item with this number.
    #[must_use]
    pub const fn new(number: NonZeroU32) -> Self {
        Self(number)
    }

    /// The number.
    #[must_use]
    pub const fn number(self) -> NonZeroU32 {
        self.0
    }
}

impl fmt::Display for BoardItemId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "B{}", self.0)
    }
}

impl FromStr for BoardItemId {
    type Err = InvalidBoardItemId;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let invalid = || InvalidBoardItemId { value: text.to_owned() };
        let digits = text.strip_prefix('B').ok_or_else(invalid)?;
        // `parse` would also take a sign, and a leading zero would give two spellings of one item.
        if digits.starts_with('0') || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(invalid());
        }
        // A number that does not fit, and the empty text, are `None`.
        let number = digits.bytes().try_fold(0_u32, |number, digit| {
            number
                .checked_mul(10)?
                .checked_add(u32::from(digit.saturating_sub(b'0')))
        });
        number.and_then(NonZeroU32::new).map(Self).ok_or_else(invalid)
    }
}

impl TryFrom<String> for BoardItemId {
    type Error = InvalidBoardItemId;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        text.parse()
    }
}

impl From<BoardItemId> for String {
    fn from(id: BoardItemId) -> Self {
        id.to_string()
    }
}

/// The number of a request for a worker, shown as `H12`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
#[serde(transparent)]
pub struct RequestId(NonZeroU64);

impl RequestId {
    /// The request with this number.
    #[must_use]
    pub const fn new(number: NonZeroU64) -> Self {
        Self(number)
    }

    /// The number.
    #[must_use]
    pub const fn number(self) -> NonZeroU64 {
        self.0
    }
}

impl fmt::Display for RequestId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "H{}", self.0)
    }
}

/// A member of a team to create.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewMember {
    /// The task of its run.
    pub task: TaskId,
    /// Its branch.
    pub branch: BranchName,
    /// Its worktree.
    pub worktree: AbsolutePath,
    /// Normal or worker.
    pub tier: BusTier,
    /// Its state when the team is created.
    pub state: MemberState,
    /// The provider of its model, for balancing the load; none when it is not known.
    pub provider: Option<String>,
}

/// A team to create.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewTeam {
    /// Its ID.
    pub id: TeamId,
    /// The repository it works on.
    pub repo: RepoName,
    /// Its coordinator; none until one is chosen.
    pub lead: Option<AgentName>,
    /// Its members by name. A team without members is refused by the bus.
    pub members: BTreeMap<AgentName, NewMember>,
}

/// A member of a team as the bus has it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct BusMember {
    /// The task of its run.
    pub task: TaskId,
    /// Its branch.
    pub branch: BranchName,
    /// Its worktree.
    pub worktree: PathBuf,
    /// Its state.
    pub state: MemberState,
    /// Normal or worker.
    pub tier: BusTier,
    /// The provider of its model; none when it is not known.
    #[serde(default)]
    pub provider: Option<String>,
}

/// An item of a team's board.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct BoardItem {
    /// Its short description.
    pub title: String,
    /// Exactly what to do and how to return the result.
    pub details: String,
    /// Who should take it.
    pub level: BoardLevel,
    /// Where it is in its life.
    pub status: BoardStatus,
    /// Who added it; the result goes to them.
    pub creator: AgentName,
    /// Who claimed it.
    #[serde(default)]
    pub assignee: Option<AgentName>,
    /// The only member that may claim it; none when anyone at its level may.
    #[serde(default, rename = "for")]
    pub designated_for: Option<AgentName>,
    /// The result submitted when it was done; empty before.
    #[serde(default)]
    pub result: String,
    /// The latest progress note of whoever holds it.
    #[serde(default)]
    pub progress: String,
    /// Who held it before it went back to the board.
    #[serde(default)]
    pub previous: Option<AgentName>,
}

/// A team as the bus has it. Only what the daemon uses is read; the rest of what the bus keeps is left alone.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct BusTeam {
    /// Its ID.
    pub id: TeamId,
    /// The repository it works on.
    pub repo: RepoName,
    /// Its coordinator; none until one is chosen.
    #[serde(default, deserialize_with = "empty_as_none")]
    pub lead: Option<AgentName>,
    /// Whether its work is finished.
    pub done: bool,
    /// Its members by name.
    pub members: BTreeMap<AgentName, BusMember>,
    /// Its board.
    #[serde(default, deserialize_with = "null_as_default")]
    pub board: BTreeMap<BoardItemId, BoardItem>,
}

/// The board of a team.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct BoardDump {
    /// The items by ID, in the order of their numbers.
    #[serde(default, deserialize_with = "null_as_default")]
    pub board: BTreeMap<BoardItemId, BoardItem>,
}

/// Reads a JSON `null` as the default of the type.
fn null_as_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

/// Reads an empty string as none.
fn empty_as_none<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: FromStr,
    T::Err: fmt::Display,
{
    let text = String::deserialize(deserializer)?;
    if text.is_empty() {
        return Ok(None);
    }
    text.parse().map(Some).map_err(D::Error::custom)
}

/// Why `team-set` woke the member.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Woken {
    /// It did not: nothing waits for the member.
    No,
    /// A message waits for it.
    Message,
    /// New work for it is on the board.
    Board,
}

/// An item to put on a team's board.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewBoardItem {
    /// Its short description.
    pub title: String,
    /// Exactly what to do and how to return the result.
    pub details: String,
    /// Who should take it.
    pub level: BoardLevel,
    /// The only member that may claim it; none lets anyone at its level.
    pub designated_for: Option<AgentName>,
}

/// A plan step handed to a worker using the bus's plan validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepRequest {
    /// The requester's plan, checked before the request is queued.
    pub plan: AbsolutePath,
    /// The step in that plan.
    pub step: ItemId,
    /// Comma-separated repository paths assigned to the worker.
    pub files: String,
    /// The command or file check that verifies the result.
    pub check: String,
    /// The work to perform on the step.
    pub doing: String,
    /// What the work is for.
    pub goal: String,
    /// The exact actions to take.
    pub steps: String,
    /// What the worker must return.
    pub returns: String,
}

/// A request for a worker to queue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Delegation {
    /// The plan step, or none for an unstructured request.
    pub step: Option<StepRequest>,
    /// The requester's team.
    pub team: TeamId,
    /// The member that asks.
    pub requester: AgentName,
    /// Its task.
    pub task: TaskId,
    /// Its repository.
    pub repo: RepoName,
    /// Its branch: the worker starts from its tip.
    pub branch: BranchName,
    /// Its worktree, which the worker may read.
    pub worktree: AbsolutePath,
    /// The command the bus runs with `_dispatch-helpers` once the request is queued.
    pub dispatcher: Program,
    /// What the worker is to do.
    pub request: String,
    /// What the worker needs to know.
    pub context: String,
}

impl Delegation {
    /// Builds the bus arguments without invoking a process.
    fn args(&self, home: &AbsolutePath) -> Args {
        let args = Args::new()
            .flag("--team", self.team.as_str())
            .flag("--as", self.requester.as_str())
            .flag("--task", self.task.as_str())
            .flag("--repo", self.repo.as_str())
            .flag("--branch", self.branch.as_str())
            .flag("--worktree", self.worktree.as_path())
            .flag("--agent-cmd", self.dispatcher.as_path())
            .flag("--home", home.as_path())
            .flag("--request", &self.request)
            .flag("--context", &self.context);
        match &self.step {
            Some(step) => args
                .flag("--plan", step.plan.as_path())
                .flag("--for", step.step.to_string())
                .flag("--files", &step.files)
                .flag("--check", &step.check)
                .flag("--do", &step.doing)
                .flag("--goal", &step.goal)
                .flag("--workdir", self.worktree.as_path())
                .flag("--steps", &step.steps)
                .flag("--returns", &step.returns),
            None => args,
        }
    }
}

/// A request for a worker, as the bus has it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct DelegationRequest {
    /// Its number.
    pub id: RequestId,
    /// The member that asked.
    pub from: AgentName,
    /// Its task.
    pub from_task: TaskId,
    /// Its repository.
    pub repo: RepoName,
    /// Its branch.
    pub branch: BranchName,
    /// Its worktree.
    pub worktree: PathBuf,
    /// What the worker is to do.
    pub request: String,
    /// What the worker needs to know.
    pub context: String,
    /// Where it is in its life.
    pub status: DelegationStatus,
    /// The worker it was given to.
    #[serde(default)]
    pub worker: Option<AgentName>,
    /// The task of the worker's run.
    #[serde(default)]
    pub helper_task: Option<TaskId>,
    /// The result; empty before.
    #[serde(default)]
    pub summary: String,
}

/// A worker request entry as listed by `helper-list --json`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct HelperEntry {
    /// Its number.
    pub id: RequestId,
    /// The member that asked.
    pub from: AgentName,
    /// Its task.
    pub from_task: TaskId,
    /// Its repository.
    pub repo: RepoName,
    /// Its branch.
    pub branch: BranchName,
    /// Where it is in its life.
    pub status: DelegationStatus,
    /// The worker it was given to.
    #[serde(default)]
    pub worker: Option<AgentName>,
    /// What the request requires; empty when none.
    #[serde(default)]
    pub requires: Vec<String>,
    /// The step of the plan it is for; empty when none.
    #[serde(default)]
    pub step: Option<String>,
    /// What the worker is to do.
    #[serde(default)]
    pub request: String,
}

/// What a requester made of the result of a worker it was given: `delegation_feedback`'s verdict.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    serde::Deserialize,
    strum::Display,
    strum::EnumString,
    strum::IntoStaticStr,
    strum::VariantNames,
)]
#[serde(try_from = "String")]
#[strum(serialize_all = "snake_case", parse_err_ty = UnknownKeyword, parse_err_fn = UnknownKeyword::of::<HelperVerdict>)]
pub enum HelperVerdict {
    /// The result was used as it came.
    Used,
    /// The result was used after the requester fixed it.
    Corrected,
    /// The result could not be used.
    Discarded,
}

impl Keyword for HelperVerdict {
    const WHAT: &'static str = "worker result verdict";
}

impl TryFrom<String> for HelperVerdict {
    type Error = UnknownKeyword;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        text.parse()
    }
}

/// What `helper-rate` answered: the request was rated, or it kept the rating it had (an agent's own request, or one
/// already rated).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HelperRated {
    /// The harness's verdict was recorded.
    Rated,
    /// The request was not rated: it was an agent's own, or it had a verdict already.
    Kept,
}

/// A worker request as `helper-list --json` lists it, with what [`HelperEntry`] leaves out: the worker's task and the
/// requester's verdict on the result.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct HelperRecord {
    /// The request as the pool reads it.
    #[serde(flatten)]
    pub entry: HelperEntry,
    /// The task the worker runs the request in; absent before a worker took it.
    #[serde(default)]
    pub helper_task: Option<TaskId>,
    /// The requester's verdict on a done result; absent before it gave one.
    #[serde(default)]
    pub verdict: Option<HelperVerdict>,
}

/// A request for a worker as the harness shows it among the requests of its task: its number, the step of the
/// requester's plan it is for, its worker and its state.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct TaskRequest {
    /// Its number.
    pub id: RequestId,
    /// The step of the requester's plan it is for; `None` for a request in the old form, or one recorded before a
    /// request named a step.
    #[serde(default)]
    pub step: Option<ItemId>,
    /// The worker it was given to; `None` before.
    #[serde(default)]
    pub worker: Option<AgentName>,
    /// Where it is in its life.
    pub status: DelegationStatus,
}

/// What a request for a worker asks, as the harness checks its result: the step of the requester's plan, the paths the
/// worker may write, the check that shows the result right and what to do. Every field is absent on a request in the old
/// form.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct RequestWork {
    /// The step of the requester's plan it is for.
    #[serde(default)]
    pub step: Option<ItemId>,
    /// The paths the worker may write; none for a request that asks for facts only.
    #[serde(default)]
    pub files: Vec<RepoPath>,
    /// What shows the result is right: a command or `exists PATH`; `None` when the request has no check.
    #[serde(default)]
    pub check: Option<String>,
    /// What to do, in the requester's words.
    #[serde(default)]
    pub doing: Option<String>,
}

/// Changes to a request for a worker; what is `None` stays as it is.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DelegationUpdate {
    /// A new status.
    pub status: Option<DelegationStatus>,
    /// The task of the worker's run.
    pub task: Option<TaskId>,
    /// The result.
    pub summary: Option<String>,
}

/// Where a checkpoint is kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckpointKey {
    /// A team's, kept by its coordinator.
    Team(TeamId),
    /// A member's own task.
    Task(TaskId),
}

impl fmt::Display for CheckpointKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Team(team) => write!(f, "team-{team}"),
            Self::Task(task) => write!(f, "task-{task}"),
        }
    }
}

/// Who a message is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Recipient {
    /// Everyone on the bus.
    All,
    /// One agent.
    Agent(AgentName),
    /// A team.
    Team(TeamId),
    /// One agent, in one of its teams: an agent in several open teams has a session in each, and the message is for
    /// the one in `team` only.
    Member {
        /// The agent.
        agent: AgentName,
        /// The team whose session of the agent the message is for.
        team: TeamId,
    },
    /// One agent, in one of its tasks: the message is for the session of `task` alone, also for a solo task, which no
    /// team of the bus holds.
    Task {
        /// The agent.
        agent: AgentName,
        /// The task whose session the message is for.
        task: TaskId,
    },
}

impl fmt::Display for Recipient {
    /// The recipient as `agentbus send --to` names it; the team of a [`Recipient::Member`] goes with `--team`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::All => f.write_str("all"),
            Self::Agent(agent) | Self::Member { agent, .. } | Self::Task { agent, .. } => write!(f, "{agent}"),
            Self::Team(team) => write!(f, "team:{team}"),
        }
    }
}

/// Why a text is not a [`FieldName`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{value:?} is not a field name: 1 to 64 letters, digits and `_`")]
pub struct InvalidFieldName {
    /// The refused text.
    pub value: String,
}

/// The name of a detail of an event: letters, digits and `_`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FieldName(String);

impl FieldName {
    /// The name's text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for FieldName {
    type Err = InvalidFieldName;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let allowed = |c: char| c.is_ascii_alphanumeric() || c == '_';
        if text.is_empty() || text.len() > MAX_FIELD_NAME_LEN || !text.chars().all(allowed) {
            return Err(InvalidFieldName { value: text.to_owned() });
        }
        Ok(Self(text.to_owned()))
    }
}

/// What to put on the bus.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outgoing {
    /// A message, as from a person.
    Chat {
        /// What it says.
        text: String,
    },
    /// An event of the harness.
    Notice {
        /// Its kind.
        kind: NoticeKind,
        /// Its details.
        fields: BTreeMap<FieldName, String>,
        /// What it says.
        text: String,
    },
}

/// A message that was put on the bus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SentMessage {
    /// Its number on the bus.
    pub id: NonZeroU64,
}

/// An agent that is running, as `agentbus status` lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveAgent {
    /// Its name.
    pub agent: AgentName,
    /// Its task.
    pub task: TaskId,
    /// Its branch.
    pub branch: BranchName,
    /// The process ID of its `agentbus serve`.
    pub pid: u32,
    /// What it last said it is doing.
    pub status: String,
}

/// What `agentbus status` reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BusStatus {
    /// The agents that are running.
    pub agents: Vec<ActiveAgent>,
    /// The reservations of shared resources, one line each, as the bus prints them: their text is free.
    pub reservations: Vec<String>,
}

/// A lead's request to investigate a conflict on an item pull request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewConflictRequest {
    /// Agent that asks for help.
    pub from_agent: AgentName,
    /// Lead task that owns the request.
    pub from_task: TaskId,
    /// Repository of the item.
    pub repo: RepoName,
    /// Branch of the requester.
    pub branch: BranchName,
    /// Task-list item whose pull request conflicts.
    pub item: ItemId,
    /// Specific conflict question.
    pub question: String,
    /// Pull request URL.
    pub pr_url: String,
    /// Pull request number.
    pub pr_number: PrNumber,
}

/// The bus of one `AGENTS_HOME`, run through the `agentbus` command.
#[derive(Debug, Clone)]
pub struct AgentBus {
    /// The `agentbus` program.
    program: Program,
    /// The `AGENTS_HOME` it runs under; the bus is `bus/` in it.
    home: AbsolutePath,
    /// How long a command may run.
    timeout: Duration,
}

/// The arguments of a command, flag by flag.
struct Args(Vec<OsString>);

impl Args {
    /// No arguments.
    fn new() -> Self {
        Self(Vec::new())
    }

    /// Adds the flag `name` with its value, as two arguments: a value that starts with `-` is still a value.
    fn flag(mut self, name: &str, value: impl AsRef<OsStr>) -> Self {
        self.0.push(OsString::from(name));
        self.0.push(value.as_ref().to_owned());
        self
    }

    /// Adds the flag `name` with its value when there is one.
    fn flag_if(self, name: &str, value: Option<impl AsRef<OsStr>>) -> Self {
        match value {
            Some(value) => self.flag(name, value),
            None => self,
        }
    }

    /// Adds a switch flag `--name` without a value.
    fn switch(mut self, name: &str) -> Self {
        self.0.push(OsString::from(name));
        self
    }

    /// Adds a switch flag `--name` if `yes` is true.
    fn switch_if(self, name: &str, yes: bool) -> Self {
        if yes { self.switch(name) } else { self }
    }

    /// Adds the arguments after `--`, which are no flags whatever they start with.
    fn positional(mut self, text: &str) -> Self {
        self.0.push(OsString::from("--"));
        self.0.push(OsString::from(text));
        self
    }
}

impl AgentBus {
    /// The bus of `home`, run with `program`.
    #[must_use]
    pub fn new(program: Program, home: AbsolutePath) -> Self {
        Self {
            program,
            home,
            timeout: DEFAULT_TIMEOUT,
        }
    }

    /// The same, with another time for a command.
    #[must_use]
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// The directory that holds the state of the bus.
    #[must_use]
    pub fn bus_dir(&self) -> PathBuf {
        self.home.as_path().join("bus")
    }

    /// Creates a team.
    ///
    /// # Errors
    /// [`AgentBusError`]; [`FailureClass::InvalidArgument`] for a team without members.
    pub async fn team_create(&self, team: &NewTeam) -> Result<(), AgentBusError> {
        let members: serde_json::Map<String, serde_json::Value> = team
            .members
            .iter()
            .map(|(name, member)| (name.to_string(), member_json(name, member)))
            .collect();
        let json = json!({
            "id": team.id.as_str(),
            "repo": team.repo.as_str(),
            "lead": team.lead.as_ref().map_or("", AgentName::as_str),
            "members": members,
        });
        self.run(BusCommand::TeamCreate, Args::new(), Some(json.to_string().as_bytes()))
            .await
            .map(drop)
    }

    /// Adds an agent with a task of its own to an open team. The bus tells the team with a notice, and the
    /// agent starts reading from it.
    ///
    /// # Errors
    /// [`AgentBusError`]; [`FailureClass::NotFound`] when the team does not exist or is finished,
    /// [`FailureClass::Conflict`] when the agent or its task is already a member,
    /// [`FailureClass::InvalidArgument`] when the member record is not valid.
    pub async fn team_add(&self, team: &TeamId, agent: &AgentName, member: &NewMember) -> Result<(), AgentBusError> {
        let command = BusCommand::TeamAdd;
        let args = Args::new()
            .flag("--team", team.as_str())
            .flag("--agent", agent.as_str())
            .flag("--member", member_json(agent, member).to_string());
        let output = self.run(command, args, None).await?;
        parse_team_added(command, &output, agent)
    }

    /// Reads a team.
    ///
    /// # Errors
    /// [`AgentBusError`]; [`FailureClass::NotFound`] for a team that does not exist.
    pub async fn team_get(&self, team: &TeamId) -> Result<BusTeam, AgentBusError> {
        let command = BusCommand::TeamGet;
        let output = self
            .run(command, Args::new().flag("--team", team.as_str()), None)
            .await?;
        decode_json(command, &output)
    }

    /// Sets the state of a member. A member that goes to sleep while something waits for it is woken at once, and
    /// the answer says why.
    ///
    /// # Errors
    /// [`AgentBusError`]; [`FailureClass::NotFound`] for a member that is not in the team.
    pub async fn team_set(
        &self,
        team: &TeamId,
        member: &AgentName,
        state: MemberState,
    ) -> Result<Woken, AgentBusError> {
        let args = Args::new()
            .flag("--team", team.as_str())
            .flag("--agent", member.as_str())
            .flag("--state", state.to_string());
        let output = self.run(BusCommand::TeamSet, args, None).await?;
        parse_woken(&output)
    }

    /// Marks a team finished. A team that does not exist or is finished already is left as it is.
    ///
    /// # Errors
    /// [`AgentBusError`].
    pub async fn team_done(&self, team: &TeamId) -> Result<(), AgentBusError> {
        self.run(BusCommand::TeamDone, Args::new().flag("--team", team.as_str()), None)
            .await
            .map(drop)
    }

    /// Exchanges two team members' task, branch and worktree bindings.
    ///
    /// # Errors
    /// [`AgentBusError`] for command failures; [`FailureClass::NotFound`] for a missing
    /// open team or member and [`FailureClass::InvalidArgument`] for identical names.
    pub async fn team_trade(&self, team: &TeamId, a: &AgentName, b: &AgentName) -> Result<(), AgentBusError> {
        let command = BusCommand::TeamTrade;
        let output = self
            .run(
                command,
                Args::new()
                    .flag("--team", team.as_str())
                    .flag("--a", a.as_str())
                    .flag("--b", b.as_str()),
                None,
            )
            .await?;
        if output.trim() == format!("TRADED {a} {b}") {
            Ok(())
        } else {
            Err(unexpected(command, &output))
        }
    }

    /// Replaces a team member with a new agent. The bus retargets any pending messages from the old to
    /// the new name and posts a replacement notice so the lead and members can update their records.
    ///
    /// # Errors
    /// [`AgentBusError`]; [`FailureClass::NotFound`] when the team or the outgoing member does not exist,
    /// [`FailureClass::Conflict`] for an existing destination member,
    /// [`FailureClass::InvalidArgument`] only for identical from/to.
    pub async fn team_replace(&self, team: &TeamId, from: &AgentName, to: &AgentName) -> Result<(), AgentBusError> {
        let command = BusCommand::TeamReplace;
        let output = self
            .run(
                command,
                Args::new()
                    .flag("--team", team.as_str())
                    .flag("--from", from.as_str())
                    .flag("--to", to.as_str()),
                None,
            )
            .await?;
        parse_replaced(command, &output, from, to)
    }

    /// Claims the coordinator role for `member` on the team's bus.
    ///
    /// # Errors
    /// [`AgentBusError`].
    pub async fn claim_lead(&self, team: &TeamId, member: &AgentName) -> Result<String, AgentBusError> {
        let command = BusCommand::ClaimLead;
        self.run(
            command,
            Args::new().flag("--team", team.as_str()).flag("--as", member.as_str()),
            None,
        )
        .await
    }

    /// Adds an item to a team's board as one of its members.
    ///
    /// # Errors
    /// [`AgentBusError`]; [`FailureClass::NotFound`] when the member it is for is not in the team,
    /// [`FailureClass::InvalidArgument`] for an item for a worker that is not easy or one without a title.
    pub async fn board_add(
        &self,
        team: &TeamId,
        member: &AgentName,
        item: &NewBoardItem,
    ) -> Result<BoardItemId, AgentBusError> {
        let args = Args::new()
            .flag("--team", team.as_str())
            .flag("--as", member.as_str())
            .flag("--title", &item.title)
            .flag("--details", &item.details)
            .flag("--level", item.level.to_string())
            .flag_if("--for", item.designated_for.as_ref().map(AgentName::as_str));
        let output = self.run(BusCommand::BoardAdd, args, None).await?;
        parse_added(&output)
    }

    /// Reads a team's board.
    ///
    /// # Errors
    /// [`AgentBusError`]; [`FailureClass::NotFound`] for a team that does not exist.
    pub async fn board_dump(&self, team: &TeamId) -> Result<BoardDump, AgentBusError> {
        let command = BusCommand::BoardDump;
        let output = self
            .run(command, Args::new().flag("--team", team.as_str()), None)
            .await?;
        decode_json(command, &output)
    }

    /// Claims an item as a member. What the item asks is in [`AgentBus::board_dump`].
    ///
    /// # Errors
    /// [`AgentBusError`]; [`FailureClass::Conflict`] for an item that is taken, [`FailureClass::Permission`] for an
    /// item that is for someone else or not easy for a worker, [`FailureClass::NotFound`] for no such item.
    pub async fn board_claim(&self, team: &TeamId, member: &AgentName, item: BoardItemId) -> Result<(), AgentBusError> {
        let args = Args::new()
            .flag("--team", team.as_str())
            .flag("--as", member.as_str())
            .flag("--id", item.to_string());
        self.run(BusCommand::BoardClaim, args, None).await.map(drop)
    }

    /// Puts the items an agent holds, or that are for it, back on the board, and returns their IDs.
    ///
    /// # Errors
    /// [`AgentBusError`]; [`FailureClass::NotFound`] for a team that does not exist.
    pub async fn board_release_agent(
        &self,
        team: &TeamId,
        agent: &AgentName,
    ) -> Result<Vec<BoardItemId>, AgentBusError> {
        let args = Args::new()
            .flag("--team", team.as_str())
            .flag("--agent", agent.as_str());
        let output = self.run(BusCommand::BoardReleaseAgent, args, None).await?;
        parse_released(&output)
    }

    /// Queues a request for a worker.
    ///
    /// # Errors
    /// [`AgentBusError`]; [`FailureClass::InvalidArgument`] for an empty request or an invalid step.
    /// A failed delegation's actionable cause is available through [`AgentBusError::delegate_refusal`].
    pub async fn delegate(&self, delegation: &Delegation) -> Result<RequestId, AgentBusError> {
        self.delegate_with_workers(delegation, &[]).await
    }

    /// Queues a request using the configured pool workers for admission.
    ///
    /// # Errors
    /// [`AgentBusError`] for the same failures as [`Self::delegate`].
    pub async fn delegate_with_workers(
        &self,
        delegation: &Delegation,
        workers: &[AgentName],
    ) -> Result<RequestId, AgentBusError> {
        let args = self.delegation_args(delegation, workers);
        let output = self.run(BusCommand::Delegate, args, None).await?;
        parse_request(&output)
    }

    /// Builds delegation arguments with pool admission context.
    fn delegation_args(&self, delegation: &Delegation, workers: &[AgentName]) -> Args {
        let args = delegation.args(&self.home);
        if workers.is_empty() {
            return args;
        }
        let workers = workers.iter().map(AgentName::as_str).collect::<Vec<_>>().join(",");
        args.flag("--workers", workers)
            .flag("--tasks-dir", self.home.as_path().join("tasks"))
    }

    /// Gives the oldest queued request to `worker`, which marks it `starting`; none when the queue is empty.
    ///
    /// # Errors
    /// [`AgentBusError`].
    pub async fn helper_next(&self, worker: &AgentName) -> Result<Option<DelegationRequest>, AgentBusError> {
        self.helper_next_with(worker, &[], None).await
    }

    /// Takes the next eligible queued request for `worker` matching `capabilities`, optionally targeting `id`.
    ///
    /// # Errors
    /// [`AgentBusError`].
    pub async fn helper_next_with(
        &self,
        worker: &AgentName,
        capabilities: &[String],
        id: Option<RequestId>,
    ) -> Result<Option<DelegationRequest>, AgentBusError> {
        let command = BusCommand::HelperNext;
        let mut args = Args::new().flag("--worker", worker.as_str());
        if !capabilities.is_empty() {
            let caps_json =
                serde_json::Value::Array(capabilities.iter().cloned().map(serde_json::Value::String).collect())
                    .to_string();
            args = args.flag("--capabilities", caps_json);
        }
        if let Some(req_id) = id {
            args = args.flag("--id", req_id.number().to_string());
        }
        let output = self.run(command, args, None).await?;
        if output.trim().is_empty() {
            return Ok(None);
        }
        decode_json(command, &output).map(Some)
    }

    /// Lists worker requests. When `all` is true, includes finished requests; otherwise open requests only.
    ///
    /// # Errors
    /// [`AgentBusError`].
    pub async fn helper_list(&self, all: bool) -> Result<Vec<HelperEntry>, AgentBusError> {
        let command = BusCommand::HelperList;
        let args = Args::new().switch("--json").switch_if("--all", all);
        let output = self.run(command, args, None).await?;
        decode_json(command, &output)
    }

    /// Lists worker requests as [`helper_list`](Self::helper_list) does, each with its worker's task and its verdict.
    ///
    /// # Errors
    /// [`AgentBusError`].
    pub async fn helper_records(&self, all: bool) -> Result<Vec<HelperRecord>, AgentBusError> {
        let command = BusCommand::HelperList;
        let args = Args::new().switch("--json").switch_if("--all", all);
        let output = self.run(command, args, None).await?;
        decode_json(command, &output)
    }

    /// Changes a request for a worker.
    ///
    /// # Errors
    /// [`AgentBusError`]; [`FailureClass::NotFound`] for a request that does not exist.
    pub async fn helper_set(&self, request: RequestId, update: &DelegationUpdate) -> Result<(), AgentBusError> {
        let args = Args::new()
            .flag("--id", request.number().to_string())
            .flag_if("--status", update.status.map(|status| status.to_string()))
            .flag_if("--task", update.task.as_ref().map(TaskId::as_str))
            .flag_if("--summary", update.summary.as_ref());
        self.run(BusCommand::HelperSet, args, None).await.map(drop)
    }

    /// Records the harness's verdict on a worker request the harness made (`helper-rate`). The bus keeps a rating
    /// already given and an agent's own request unrated; the answer says which.
    ///
    /// # Errors
    /// [`AgentBusError`]; [`FailureClass::NotFound`] for a request that does not exist.
    pub async fn helper_rate(
        &self,
        request: RequestId,
        verdict: HelperVerdict,
        note: &str,
    ) -> Result<HelperRated, AgentBusError> {
        let command = BusCommand::HelperRate;
        let args = Args::new()
            .flag("--id", request.number().to_string())
            .flag("--verdict", verdict.to_string())
            .flag("--note", note);
        let output = self.run(command, args, None).await?;
        parse_rated(&output)
    }

    /// Changes an owned request and atomically publishes its final notice on settlement.
    ///
    /// # Errors
    /// [`AgentBusError`] for bus failures, including a missing request.
    pub async fn helper_owned(
        &self,
        request: RequestId,
        owner: RequestOwner<'_>,
        change: OwnedChange<'_>,
    ) -> Result<OwnedOutcome, AgentBusError> {
        let (action, status, summary, notice) = match change {
            OwnedChange::Start => ("start", None, None, None),
            OwnedChange::Retry => ("retry", None, None, None),
            OwnedChange::Settle {
                result,
                summary,
                notice,
            } => (
                "settle",
                Some(match result {
                    RequestResult::Done => "done",
                    RequestResult::Failed => "failed",
                    RequestResult::Unclear => "unclear",
                }),
                Some(summary),
                Some(notice),
            ),
        };
        let mut input = serde_json::Map::from_iter([
            ("id".to_owned(), json!(request.number())),
            ("worker".to_owned(), json!(owner.worker.as_str())),
            ("task".to_owned(), json!(owner.task.as_str())),
            ("run".to_owned(), json!(owner.run.as_str())),
            ("action".to_owned(), json!(action)),
        ]);
        for (key, value) in [("status", status), ("summary", summary), ("notice", notice)] {
            if let Some(value) = value {
                input.insert(key.to_owned(), json!(value));
            }
        }
        let input = serde_json::Value::Object(input);
        let command = BusCommand::HelperOwned;
        let output = self
            .run(command, Args::new().flag("--input", input.to_string()), None)
            .await?;
        decode_json(command, &output)
    }

    /// Whether a request was created with durable execution ownership enabled.
    ///
    /// # Errors
    /// [`AgentBusError`] when the request cannot be read or decoded.
    pub async fn helper_recovery(&self, request: RequestId) -> Result<bool, AgentBusError> {
        #[derive(Deserialize)]
        struct Metadata {
            #[serde(default)]
            recovery: bool,
        }
        let command = BusCommand::HelperGet;
        let output = self
            .run(command, Args::new().flag("--id", request.number().to_string()), None)
            .await?;
        let metadata: Metadata = decode_json(command, &output)?;
        Ok(metadata.recovery)
    }

    /// Reads the durable run claim, absent on requests from before execution ownership.
    ///
    /// # Errors
    /// [`AgentBusError`] when the request cannot be read or decoded.
    pub async fn helper_attempt_run(
        &self,
        request: RequestId,
    ) -> Result<Option<agent_core::ids::RunId>, AgentBusError> {
        #[derive(Deserialize)]
        struct Metadata {
            /// The durable execution claim; absent before the first owned dispatch.
            #[serde(default)]
            attempt_run: Option<agent_core::ids::RunId>,
        }
        let command = BusCommand::HelperGet;
        let output = self
            .run(command, Args::new().flag("--id", request.number().to_string()), None)
            .await?;
        let metadata: Metadata = decode_json(command, &output)?;
        Ok(metadata.attempt_run)
    }

    /// Reads a request for a worker.
    ///
    /// # Errors
    /// [`AgentBusError`]; [`FailureClass::NotFound`] for a request that does not exist.
    pub async fn helper_get(&self, request: RequestId) -> Result<DelegationRequest, AgentBusError> {
        let command = BusCommand::HelperGet;
        let output = self
            .run(command, Args::new().flag("--id", request.number().to_string()), None)
            .await?;
        decode_json(command, &output)
    }

    /// What the request `request` asks, for the check of its result.
    ///
    /// # Errors
    /// [`AgentBusError`]; [`FailureClass::NotFound`] for a request that does not exist.
    pub async fn helper_work(&self, request: RequestId) -> Result<RequestWork, AgentBusError> {
        let command = BusCommand::HelperGet;
        let output = self
            .run(command, Args::new().flag("--id", request.number().to_string()), None)
            .await?;
        decode_json(command, &output)
    }

    /// The requests for workers that runs of `task` made, oldest first; none for a task that made none.
    ///
    /// # Errors
    /// [`AgentBusError`].
    pub async fn helper_dump(&self, task: &TaskId) -> Result<Vec<TaskRequest>, AgentBusError> {
        let command = BusCommand::HelperDump;
        let output = self
            .run(command, Args::new().flag("--task", task.as_str()), None)
            .await?;
        decode_json(command, &output)
    }

    /// The checkpoint kept under `key`; none when there is none.
    ///
    /// # Errors
    /// [`AgentBusError`].
    pub async fn checkpoint_get(&self, key: &CheckpointKey) -> Result<Option<String>, AgentBusError> {
        let output = self
            .run(
                BusCommand::CheckpointGet,
                Args::new().flag("--key", key.to_string()),
                None,
            )
            .await?;
        Ok((!output.is_empty()).then_some(output))
    }

    /// Puts a message on the bus.
    ///
    /// # Errors
    /// [`AgentBusError`]; [`FailureClass::InvalidArgument`] for an empty text.
    pub async fn send(
        &self,
        from: &AgentName,
        to: &Recipient,
        message: &Outgoing,
    ) -> Result<SentMessage, AgentBusError> {
        let mut args = Args::new().flag("--from", from.as_str()).flag("--to", to.to_string());
        match to {
            Recipient::Member { team, .. } => args = args.flag("--team", team.to_string()),
            Recipient::Task { task, .. } => args = args.flag("--for-task", task.to_string()),
            Recipient::All | Recipient::Agent(_) | Recipient::Team(_) => {}
        }
        let text = match message {
            Outgoing::Chat { text } => text,
            Outgoing::Notice { kind, fields, text } => {
                args = args.flag("--notice", kind.to_string());
                for (name, value) in fields {
                    args = args.flag("--field", format!("{}={value}", name.as_str()));
                }
                text
            }
        };
        let output = self.run(BusCommand::Send, args.positional(text), None).await?;
        parse_sent(&output)
    }

    /// The agents that are running and the reservations.
    ///
    /// # Errors
    /// [`AgentBusError`].
    pub async fn status(&self) -> Result<BusStatus, AgentBusError> {
        let output = self.run(BusCommand::Status, Args::new(), None).await?;
        parse_status(&output)
    }

    /// Takes the next queued investigation without restricting its requesting task.
    ///
    /// # Errors
    /// [`AgentBusError`] if the bus fails or returns invalid data.
    pub async fn inv_next(
        &self,
        queue_max: NonZeroUsize,
        slots: NonZeroUsize,
    ) -> Result<Option<Investigation>, AgentBusError> {
        self.inv_next_for_tasks(queue_max, slots, &BTreeSet::new()).await
    }

    /// Takes the next eligible queued investigation request, marking it `starting`; none when the queue is empty
    /// or active investigators reached `slots`. An empty task set includes all requesters.
    ///
    /// # Errors
    /// [`AgentBusError`].
    pub async fn inv_next_for_tasks(
        &self,
        queue_max: NonZeroUsize,
        slots: NonZeroUsize,
        tasks: &BTreeSet<TaskId>,
    ) -> Result<Option<Investigation>, AgentBusError> {
        let command = BusCommand::InvNext;
        let mut args = Args::new()
            .flag("--queue-max", queue_max.to_string())
            .flag("--inv-slots", slots.to_string());
        for task in tasks {
            args = args.flag("--task", task.as_str());
        }
        let output = self.run(command, args, None).await?;
        if output.trim().is_empty() {
            return Ok(None);
        }
        // Decode the raw value first so the id is recoverable if the typed decode fails.
        let raw: serde_json::Value =
            serde_json::from_str(&output).map_err(|source| AgentBusError::Decode { command, source })?;
        let id = raw
            .get("id")
            .and_then(serde_json::Value::as_u64)
            .and_then(|n| u32::try_from(n).ok().and_then(NonZeroU32::new));
        serde_json::from_value(raw).map(Some).map_err(|source| {
            // `inv-next` already marked the request `starting`; return the id so the caller can
            // requeue or fail the request.
            match id {
                Some(id) => AgentBusError::Unexpected {
                    command,
                    output: format!("could not decode request #{id}"),
                    source: Some(source),
                },
                None => AgentBusError::Decode { command, source },
            }
        })
    }

    /// Sets the status of an investigation request.
    ///
    /// # Errors
    /// [`AgentBusError`]; [`FailureClass::NotFound`] for an investigation that does not exist.
    pub async fn inv_set(&self, id: NonZeroU32, transition: &InvTransition) -> Result<(), AgentBusError> {
        let mut args = Args::new().flag("--id", id.to_string());
        match transition {
            InvTransition::Running { task } => {
                args = args.flag("--status", "running").flag("--inv-task", task.as_str());
            }
            InvTransition::Done { summary } => {
                args = args.flag("--status", "done").flag("--summary", summary);
            }
            InvTransition::Failed { reason } => {
                args = args.flag("--status", "failed").flag("--summary", reason);
            }
            InvTransition::Requeued => {
                args = args.flag("--status", "queued");
            }
        }
        self.run(BusCommand::InvSet, args, None).await.map(drop)
    }

    /// Reads an investigation by ID.
    ///
    /// # Errors
    /// [`AgentBusError`]; [`FailureClass::NotFound`] if no such investigation exists.
    pub async fn inv_get(&self, id: NonZeroU32) -> Result<Investigation, AgentBusError> {
        let command = BusCommand::InvGet;
        let args = Args::new().flag("--id", id.to_string());
        let output = self.run(command, args, None).await?;
        decode_json(command, &output)
    }

    /// Files a conflict investigation and returns its new bus id.
    ///
    /// # Errors
    /// [`AgentBusError`] if the command fails or prints an invalid id.
    pub async fn inv_add_conflict(&self, req: &NewConflictRequest) -> Result<NonZeroU32, AgentBusError> {
        let command = BusCommand::InvAdd;
        let args = Args::new()
            .flag("--kind", "conflict")
            .flag("--from-agent", req.from_agent.to_string())
            .flag("--from-task", req.from_task.to_string())
            .flag("--repo", req.repo.to_string())
            .flag("--branch", req.branch.to_string())
            .flag("--item", req.item.to_string())
            .flag("--question", &req.question)
            .flag("--pr-url", &req.pr_url)
            .flag("--pr-number", req.pr_number.to_string())
            .flag("--tasks-dir", self.home.as_path().join("tasks"));
        let output = self.run(command, args, None).await?;
        decode_json(command, &output)
    }

    /// Lists open investigations (pending or in progress).
    ///
    /// # Errors
    /// [`AgentBusError`].
    pub async fn inv_open(&self) -> Result<Vec<Investigation>, AgentBusError> {
        let command = BusCommand::InvList;
        let output = self.run(command, Args::new(), None).await?;
        let mut ids = Vec::new();
        for line in output.lines() {
            let trimmed = line.trim_start();
            if let Some(rest) = trimmed.strip_prefix('#') {
                let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
                let Ok(id) = digits.parse::<NonZeroU32>() else {
                    return Err(unexpected(BusCommand::InvList, &output));
                };
                ids.push(id);
            }
        }
        let mut items = Vec::with_capacity(ids.len());
        for id in ids {
            items.push(self.inv_get(id).await?);
        }
        Ok(items)
    }

    /// Runs `command` with `args` against this bus and returns what it printed. The bus is named with `--dir`, which
    /// wins over `AGENTBUS_DIR` of the environment, and in `AGENTS_HOME`, where the command writes its log: nothing
    /// but this `AgentBus` decides which bus a command works on.
    async fn run(&self, command: BusCommand, args: Args, input: Option<&[u8]>) -> Result<String, AgentBusError> {
        let span = agentbus_span(command);
        async move {
            let mut process = tokio::process::Command::new(self.program.as_path());
            process
                .arg(command.to_string())
                .arg("--dir")
                .arg(self.bus_dir())
                .args(args.0)
                .env("AGENTS_HOME", self.home.as_path());
            let limits = CaptureLimits {
                timeout: self.timeout,
                max_bytes: MAX_OUTPUT_BYTES,
            };
            let attempt = crate::history::calls::Attempt::new(
                crate::history::calls::Tool::Agentbus,
                command.to_string(),
                &process,
            );
            let started = std::time::Instant::now();
            let mut partial = PartialOutput::default();
            let captured = capture_feeding(process, limits, input, None, &mut partial).await;
            let duration = started.elapsed();
            crate::history::calls::record(attempt, duration, &captured, &partial);
            let captured = match captured {
                Ok(captured) => {
                    let code = match captured.exit {
                        ExitReport::Exited { code } => Some(code),
                        ExitReport::Signaled { .. } => None,
                    };
                    let status = if captured.exit.succeeded() { "ok" } else { "failed" };
                    crate::history::log_outside_call("agentbus", &command.to_string(), duration, code, status);
                    captured
                }
                Err(source) => {
                    crate::history::log_outside_call("agentbus", &command.to_string(), duration, None, "error");
                    return Err(AgentBusError::Run { command, source });
                }
            };
            outcome(command, captured)
        }
        .instrument(span)
        .await
    }
}

/// The callsite for directly constructed `agentbus` operation spans.
static AGENTBUS_CALLSITE: tracing::callsite::DefaultCallsite =
    tracing::callsite::DefaultCallsite::new(&AGENTBUS_METADATA);

/// The stable metadata and fields of an `agentbus` operation span.
static AGENTBUS_METADATA: tracing::Metadata<'static> = tracing::Metadata::new(
    "agentbus",
    module_path!(),
    tracing::Level::DEBUG,
    Some(file!()),
    Some(line!()),
    Some(module_path!()),
    tracing::field::FieldSet::new(&["operation"], tracing::callsite::Identifier(&AGENTBUS_CALLSITE)),
    tracing::metadata::Kind::SPAN,
);

/// Opens an `agentbus` operation span without consulting the process-wide macro-interest cache.
fn agentbus_span(command: BusCommand) -> tracing::Span {
    crate::history::ensure_scoped_callsites();
    let operation = command.to_string();
    let operation_text = operation.as_str();
    let fields = AGENTBUS_METADATA.fields();
    let field_list = fields.iter().collect::<Vec<_>>();
    let [operation_field] = field_list.as_slice() else {
        // The static metadata and this destructuring must change together.
        return tracing::Span::none();
    };
    let entries = [(operation_field, Some(&operation_text as &dyn tracing::field::Value))];
    tracing::Span::new(&AGENTBUS_METADATA, &fields.value_set(&entries))
}

/// Decodes the JSON a command printed.
fn decode_json<T: serde::de::DeserializeOwned>(command: BusCommand, output: &str) -> Result<T, AgentBusError> {
    serde_json::from_str(output).map_err(|source| AgentBusError::Decode { command, source })
}

/// The error for output that is not in the format of `command`.
fn unexpected(command: BusCommand, output: &str) -> AgentBusError {
    AgentBusError::Unexpected {
        command,
        output: diagnostic(output.as_bytes()),
        source: None,
    }
}

/// A few characters of what a command printed, for an error: invalid UTF-8 is replaced, because the text is for a
/// human to read.
fn diagnostic(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes)
        .trim()
        .chars()
        .take(MAX_DIAGNOSTIC_CHARS)
        .collect()
}

/// What a finished command says: its standard output when it succeeded, an error when it did not.
fn outcome(command: BusCommand, captured: Captured) -> Result<String, AgentBusError> {
    match captured.exit {
        ExitReport::Signaled { signal } => Err(AgentBusError::Killed { command, signal }),
        ExitReport::Exited { code: 0 } => {
            if captured.stdout.dropped > 0 {
                return Err(AgentBusError::OutputTooLong {
                    command,
                    limit: MAX_OUTPUT_BYTES,
                });
            }
            String::from_utf8(captured.stdout.bytes).map_err(|source| AgentBusError::NotUtf8 { command, source })
        }
        ExitReport::Exited { code } => {
            let said = diagnostic(&captured.stderr.bytes);
            // `agentbus` puts its own name in front of what it says.
            let message = match said.strip_prefix("agentbus:") {
                Some(rest) => rest.trim_start().to_owned(),
                None => said,
            };
            Err(AgentBusError::Failed {
                command,
                exit_code: code,
                class: FailureClass::from_exit_code(code),
                message,
            })
        }
    }
}

/// The ID of the item `board-add` reports: `Added B12 (normal). ...`.
fn parse_added(output: &str) -> Result<BoardItemId, AgentBusError> {
    output
        .trim_start()
        .strip_prefix("Added ")
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|word| word.parse().ok())
        .ok_or_else(|| unexpected(BusCommand::BoardAdd, output))
}

/// Why `team-set` woke a member: nothing, `waking` or `waking (board)`.
fn parse_woken(output: &str) -> Result<Woken, AgentBusError> {
    match output.trim() {
        "" => Ok(Woken::No),
        "waking" => Ok(Woken::Message),
        "waking (board)" => Ok(Woken::Board),
        _ => Err(unexpected(BusCommand::TeamSet, output)),
    }
}

/// The output of `team-replace`: `REPLACED <from> <to>`.
fn parse_replaced(command: BusCommand, output: &str, from: &AgentName, to: &AgentName) -> Result<(), AgentBusError> {
    let expected = format!("REPLACED {from} {to}");
    if output.trim() == expected {
        Ok(())
    } else {
        Err(unexpected(command, output))
    }
}

/// The output of `team-add`: `ADDED <agent>`.
fn parse_team_added(command: BusCommand, output: &str, agent: &AgentName) -> Result<(), AgentBusError> {
    if output.trim() == format!("ADDED {agent}") {
        Ok(())
    } else {
        Err(unexpected(command, output))
    }
}

/// The JSON of one member for `team-create` and `team-add`: the agent's name is the key in the team and is
/// repeated in the record.
fn member_json(name: &AgentName, member: &NewMember) -> serde_json::Value {
    let mut json = json!({
        "agent": name.as_str(),
        "task": member.task.as_str(),
        "branch": member.branch.as_str(),
        "worktree": member.worktree.as_path(),
        "state": member.state.to_string(),
        "tier": member.tier.to_string(),
    });
    if let (Some(provider), Some(object)) = (&member.provider, json.as_object_mut()) {
        object.insert("provider".to_owned(), json!(provider));
    }
    json
}

/// The IDs `board-release-agent` prints, one a line.
fn parse_released(output: &str) -> Result<Vec<BoardItemId>, AgentBusError> {
    output
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|line| {
            line.parse()
                .ok()
                .ok_or_else(|| unexpected(BusCommand::BoardReleaseAgent, output))
        })
        .collect()
}

/// The number at the start of `text`, when it is a number above 0 and is followed by a space or the end.
fn leading_number(text: &str) -> Option<NonZeroU64> {
    let end = text.find(|c: char| !c.is_ascii_digit()).unwrap_or(text.len());
    let (digits, rest) = text.split_at_checked(end)?;
    if !(rest.is_empty() || rest.starts_with(' ')) {
        return None;
    }
    digits.parse().ok()
}

/// The number of the request `delegate` accepted: `Request H12 accepted. ...`.
fn parse_request(output: &str) -> Result<RequestId, AgentBusError> {
    output
        .trim_start()
        .strip_prefix("Request H")
        .and_then(leading_number)
        .map(RequestId::new)
        .ok_or_else(|| unexpected(BusCommand::Delegate, output))
}

/// The answer of `helper-rate`: `rated H<n>` or `kept H<n>`.
fn parse_rated(output: &str) -> Result<HelperRated, AgentBusError> {
    let line = output.trim();
    line.strip_prefix("rated H")
        .map(|rest| (HelperRated::Rated, rest))
        .or_else(|| line.strip_prefix("kept H").map(|rest| (HelperRated::Kept, rest)))
        .and_then(|(answer, rest)| rest.parse::<NonZeroU64>().ok().map(|_| answer))
        .ok_or_else(|| unexpected(BusCommand::HelperRate, output))
}

/// The message `send` printed: `[#12 2026-11-12 10:00:00] from → to: text`.
fn parse_sent(output: &str) -> Result<SentMessage, AgentBusError> {
    output
        .trim_start()
        .strip_prefix("[#")
        .and_then(leading_number)
        .map(|id| SentMessage { id })
        .ok_or_else(|| unexpected(BusCommand::Send, output))
}

/// What a line of the agents' part of the status is.
enum AgentLine {
    /// A record of an agent.
    Record(ActiveAgent),
    /// Shaped like a record (`  name — task (branch) pid 123, status: text`) but with a name, a task, a branch or a
    /// pid that is none: the bus listed an agent that cannot be read, which is an error, not a text to go on with.
    Malformed,
    /// Not shaped like a record: the next line of a status text.
    Text,
}

/// Reads one line of the agents' part: `  name — task (branch) pid 123, status: text`. The status is as printed, not
/// trimmed: its text may go on in the next lines.
fn parse_agent_line(line: &str) -> AgentLine {
    let Some(parts) = split_agent_line(line) else {
        return AgentLine::Text;
    };
    let record = (|| {
        Some(ActiveAgent {
            agent: parts.agent.parse().ok()?,
            task: parts.task.parse().ok()?,
            branch: parts.branch.parse().ok()?,
            pid: parts.pid.trim().parse().ok()?,
            status: parts.status.to_owned(),
        })
    })();
    record.map_or(AgentLine::Malformed, AgentLine::Record)
}

/// The text fields of an agent's line, before they are read as typed values.
struct AgentLineParts<'a> {
    /// The agent's name.
    agent: &'a str,
    /// The task.
    task: &'a str,
    /// The branch.
    branch: &'a str,
    /// The process id.
    pid: &'a str,
    /// The status, as printed.
    status: &'a str,
}

/// Cuts an agent's line at its separators; `None` when it is not shaped like one.
fn split_agent_line(line: &str) -> Option<AgentLineParts<'_>> {
    let rest = line.strip_prefix("  ")?;
    let (agent, rest) = rest.split_once(" — ")?;
    let (task, rest) = rest.split_once(" (")?;
    let (branch, rest) = rest.split_once(") pid ")?;
    let (pid, status) = rest.split_once(", status:")?;
    // The pid is a number in every record the bus prints; a line without one is a text.
    if pid.trim().is_empty() || !pid.trim().bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    Some(AgentLineParts {
        agent,
        task,
        branch,
        pid,
        status,
    })
}

/// Adds a line that is no record to the free text of the record before it: the bus prints a status, a resource or a
/// purpose with its line breaks as they are, so they cannot be told from records. `None` when no record is there.
fn continue_text(text: Option<&mut String>, line: &str) -> Option<()> {
    let text = text?;
    text.push('\n');
    text.push_str(line);
    Some(())
}

/// The report of `status`: the agents, then `Reservations:`, then `No reservations.` or one `- ...` record each.
/// A line that starts no record goes on the text of the record before it; a text that is itself a line of a record
/// (`Reservations:` alone, say) cannot be told from one, which no reader of this output can.
fn parse_status(output: &str) -> Result<BusStatus, AgentBusError> {
    let bad = || unexpected(BusCommand::Status, output);
    let mut lines = output.lines();
    if lines.next() != Some("Active agents:") {
        return Err(bad());
    }
    let mut agents: Vec<ActiveAgent> = Vec::new();
    loop {
        match lines.next().ok_or_else(bad)? {
            "Reservations:" => break,
            "  (none)" if agents.is_empty() => {}
            line => match parse_agent_line(line) {
                AgentLine::Record(agent) => agents.push(agent),
                AgentLine::Malformed => return Err(bad()),
                AgentLine::Text => {
                    continue_text(agents.last_mut().map(|last| &mut last.status), line).ok_or_else(bad)?;
                }
            },
        }
    }
    for agent in &mut agents {
        agent.status = agent.status.trim().to_owned();
    }
    let mut reservations: Vec<String> = Vec::new();
    for line in lines {
        if line.starts_with("- ") {
            reservations.push(line.to_owned());
        } else if !(line == "No reservations." && reservations.is_empty()) {
            continue_text(reservations.last_mut(), line).ok_or_else(bad)?;
        }
    }
    for reservation in &mut reservations {
        reservation.truncate(reservation.trim_end().len());
    }
    Ok(BusStatus { agents, reservations })
}

#[cfg(test)]
#[path = "agentbus/step_request/tests.rs"]
mod step_request_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::process::{ExitReport, Stream};

    // Rule: a listed request carries the worker's task and the requester's verdict; an old one, or one not taken or
    // not rated yet, reads without them.
    #[test]
    fn a_listed_request_reads_its_workers_task_and_verdict_and_an_old_one_reads_without() {
        let output = r#"[{"id":4,"from":"claude-1","from_task":"task-20261125-073049-g85c","repo":"example",
            "branch":"agents/claude-1/test","status":"done","worker":"glm-1","step":"6.1",
            "helper_task":"task-20261125-075745-w8vj","verdict":"corrected","created":"2026-11-25 08:56:26"},
            {"id":5,"from":"claude-1","from_task":"task-20261125-073049-g85c","repo":"example",
            "branch":"agents/claude-1/test","status":"queued"}]"#;

        let read: Vec<HelperRecord> = decode_json(BusCommand::HelperList, output).unwrap();

        assert_eq!(read.len(), 2);
        assert_eq!(read[0].entry.worker, Some("glm-1".parse().unwrap()));
        assert_eq!(read[0].helper_task, Some("task-20261125-075745-w8vj".parse().unwrap()));
        assert_eq!(read[0].verdict, Some(HelperVerdict::Corrected));
        assert_eq!(read[1].entry.status, DelegationStatus::Queued);
        assert_eq!(read[1].helper_task, None);
        assert_eq!(read[1].verdict, None);
    }

    #[test]
    fn a_listed_request_with_an_unknown_verdict_is_refused() {
        let output = r#"[{"id":4,"from":"claude-1","from_task":"task-20261125-073049-g85c","repo":"example",
            "branch":"agents/claude-1/test","status":"done","verdict":"liked"}]"#;

        decode_json::<Vec<HelperRecord>>(BusCommand::HelperList, output).unwrap_err();
    }

    #[test]
    fn a_request_of_a_task_reads_its_step_and_its_worker_and_an_old_one_reads_without() {
        let output = r#"[{"id":3,"from":"claude-1","from_task":"task-a","step":"1.2","worker":"glm-1","status":"done"},
            {"id":4,"from":"claude-1","from_task":"task-a","status":"queued"}]"#;

        let read: Vec<TaskRequest> = decode_json(BusCommand::HelperDump, output).unwrap();

        assert_eq!(
            read,
            [
                TaskRequest {
                    id: RequestId::new(NonZeroU64::new(3).unwrap()),
                    step: Some("1.2".parse().unwrap()),
                    worker: Some("glm-1".parse().unwrap()),
                    status: DelegationStatus::Done,
                },
                TaskRequest {
                    id: RequestId::new(NonZeroU64::new(4).unwrap()),
                    step: None,
                    worker: None,
                    status: DelegationStatus::Queued,
                },
            ]
        );
    }

    fn captured(exit: ExitReport, stdout: &[u8], stderr: &[u8]) -> Captured {
        Captured {
            exit,
            stdout: Stream {
                bytes: stdout.to_vec(),
                dropped: 0,
            },
            stderr: Stream {
                bytes: stderr.to_vec(),
                dropped: 0,
            },
        }
    }

    fn exited(code: i32) -> ExitReport {
        ExitReport::Exited { code }
    }

    // Rule: the exit statuses 2 to 10 are the classes of failure `agentbus` gives; any other status is no class.
    #[test]
    fn an_exit_status_is_a_class_of_failure_when_agentbus_gives_it_one() {
        let classes = [
            (2, FailureClass::InvalidArgument),
            (3, FailureClass::NotFound),
            (4, FailureClass::NotInTeam),
            (5, FailureClass::Permission),
            (6, FailureClass::Conflict),
            (7, FailureClass::InvalidState),
            (8, FailureClass::Storage),
            (9, FailureClass::UnknownTool),
            (10, FailureClass::Process),
        ];
        for (code, class) in classes {
            assert_eq!(FailureClass::from_exit_code(code), class, "{code}");
        }
        for code in [-1, 0, 1, 11, 127, 255] {
            assert_eq!(FailureClass::from_exit_code(code), FailureClass::Unclassified, "{code}");
        }
    }

    #[test]
    fn a_command_that_succeeded_gives_its_output() {
        let done = captured(exited(0), "héllo\n".as_bytes(), b"noise");

        assert_eq!(outcome(BusCommand::Status, done).unwrap(), "héllo\n");
    }

    #[test]
    fn a_command_that_failed_gives_its_class_and_what_it_said_without_its_name() {
        let failed = captured(exited(3), b"", b"agentbus: no team team-x\n");

        let error = outcome(BusCommand::TeamGet, failed).unwrap_err();

        assert!(
            matches!(&error, AgentBusError::Failed { command: BusCommand::TeamGet, exit_code: 3, class: FailureClass::NotFound, message }
                if message == "no team team-x"),
            "{error:?}"
        );
        assert_eq!(error.class(), Some(FailureClass::NotFound));
    }

    #[test]
    fn what_a_failed_command_said_is_bounded_and_read_as_text_even_when_it_is_not_utf8() {
        let mut said = vec![0xff_u8];
        said.extend("ż".repeat(5000).as_bytes());

        let error = outcome(BusCommand::TeamGet, captured(exited(8), b"", &said)).unwrap_err();

        assert!(
            matches!(&error, AgentBusError::Failed { message, .. } if message.chars().count() == 2048),
            "{error:?}"
        );
    }

    #[test]
    fn a_command_ended_by_a_signal_is_killed() {
        let error = outcome(BusCommand::Send, captured(ExitReport::Signaled { signal: 9 }, b"", b"")).unwrap_err();

        assert!(
            matches!(
                error,
                AgentBusError::Killed {
                    command: BusCommand::Send,
                    signal: 9
                }
            ),
            "{error:?}"
        );
        assert_eq!(error.class(), None);
    }

    #[test]
    fn output_over_the_limit_is_an_error_because_it_is_cut() {
        let mut long = captured(exited(0), b"{", b"");
        long.stdout.dropped = 1;

        let error = outcome(BusCommand::TeamGet, long).unwrap_err();

        assert!(
            matches!(error, AgentBusError::OutputTooLong { command: BusCommand::TeamGet, limit } if limit == MAX_OUTPUT_BYTES),
            "{error:?}"
        );
    }

    #[test]
    fn output_that_is_not_utf8_is_an_error() {
        let error = outcome(BusCommand::Status, captured(exited(0), &[0xff, 0xfe], b"")).unwrap_err();

        assert!(
            matches!(
                error,
                AgentBusError::NotUtf8 {
                    command: BusCommand::Status,
                    ..
                }
            ),
            "{error:?}"
        );
    }

    #[test]
    fn board_add_reports_the_id_of_the_item() {
        let line = "Added B12 (normal). The result will arrive as a message from whoever does it.\n";

        assert_eq!(parse_added(line).unwrap().to_string(), "B12");
    }

    #[test]
    fn a_board_add_report_that_names_no_item_is_unexpected() {
        for text in [
            "",
            "Added",
            "Added Bx (normal).",
            "Added B0 (easy).",
            "Added 12 (easy).",
            "No team\n",
        ] {
            let error = parse_added(text).unwrap_err();

            assert!(
                matches!(
                    error,
                    AgentBusError::Unexpected {
                        command: BusCommand::BoardAdd,
                        ..
                    }
                ),
                "{text:?}: {error:?}"
            );
        }
    }

    #[test]
    fn team_set_reports_why_it_woke_the_member() {
        assert_eq!(parse_woken("").unwrap(), Woken::No);
        assert_eq!(parse_woken("waking\n").unwrap(), Woken::Message);
        assert_eq!(parse_woken("waking (board)\n").unwrap(), Woken::Board);
    }

    #[test]
    fn a_team_set_report_that_is_none_of_those_is_unexpected() {
        let error = parse_woken("sleeping\n").unwrap_err();

        assert!(
            matches!(
                error,
                AgentBusError::Unexpected {
                    command: BusCommand::TeamSet,
                    ..
                }
            ),
            "{error:?}"
        );
    }

    #[test]
    fn released_items_are_read_one_to_a_line() {
        let ids: Vec<String> = parse_released("B1\nB3\n")
            .unwrap()
            .iter()
            .map(ToString::to_string)
            .collect();

        assert_eq!(ids, ["B1", "B3"]);
        assert_eq!(parse_released("").unwrap(), []);
    }

    #[test]
    fn a_released_line_that_is_no_item_is_unexpected() {
        let error = parse_released("B1\nxyz\n").unwrap_err();

        assert!(
            matches!(
                error,
                AgentBusError::Unexpected {
                    command: BusCommand::BoardReleaseAgent,
                    ..
                }
            ),
            "{error:?}"
        );
    }

    #[test]
    fn delegate_reports_the_number_of_the_request() {
        let text = "Request H7 accepted. The worker gets the state of your branch's last commit.\n";

        assert_eq!(parse_request(text).unwrap().to_string(), "H7");
    }

    #[test]
    fn a_delegate_report_without_a_request_number_is_unexpected() {
        for text in ["", "Request H0 accepted.", "Request accepted.", "accepted H7"] {
            let error = parse_request(text).unwrap_err();

            assert!(
                matches!(
                    error,
                    AgentBusError::Unexpected {
                        command: BusCommand::Delegate,
                        ..
                    }
                ),
                "{text:?}: {error:?}"
            );
        }
    }

    #[test]
    fn send_reports_the_number_of_the_message() {
        let line = "[#12 2026-11-12 10:00:00] claude-1 → team:team-x: hello [#99 not this]\n";

        assert_eq!(parse_sent(line).unwrap().id.get(), 12);
    }

    #[test]
    fn a_send_report_without_a_message_number_is_unexpected() {
        for text in ["", "[#0 2026-11-12 10:00:00] a → b: x", "[# ] x", "12", "[#x 1] a"] {
            let error = parse_sent(text).unwrap_err();

            assert!(
                matches!(
                    error,
                    AgentBusError::Unexpected {
                        command: BusCommand::Send,
                        ..
                    }
                ),
                "{text:?}: {error:?}"
            );
        }
    }

    #[test]
    fn status_without_agents_or_reservations_is_empty() {
        let report = parse_status("Active agents:\n  (none)\nReservations:\nNo reservations.\n").unwrap();

        assert_eq!(
            report,
            BusStatus {
                agents: Vec::new(),
                reservations: Vec::new()
            }
        );
    }

    #[test]
    fn status_lists_the_agents_with_their_free_text_status_and_the_reservations_as_lines() {
        let text = "Active agents:\n\
            \x20 claude-1 — task-20261112-134008-ab12 (agents/claude-1/item-1) pid 4242, status: reviewing (the diff), 2 left\n\
            \x20 codex-1 — task-20261112-134009-cd34 (agents/codex-1/item-2) pid 77, status: \n\
            Reservations:\n\
            - serial-port: codex-1 (task task-20261112-134009-cd34) since 2026-11-12 10:00:00, purpose: flashing\n\
            - lab: claude-1 (task task-20261112-134008-ab12) since 2026-11-12 10:05:00\n";

        let report = parse_status(text).unwrap();

        let agents: Vec<_> = report
            .agents
            .iter()
            .map(|agent| {
                (
                    agent.agent.as_str(),
                    agent.task.as_str(),
                    agent.branch.as_str(),
                    agent.pid,
                    agent.status.as_str(),
                )
            })
            .collect();
        assert_eq!(
            agents,
            [
                (
                    "claude-1",
                    "task-20261112-134008-ab12",
                    "agents/claude-1/item-1",
                    4242,
                    "reviewing (the diff), 2 left"
                ),
                ("codex-1", "task-20261112-134009-cd34", "agents/codex-1/item-2", 77, ""),
            ]
        );
        assert_eq!(
            report.reservations,
            [
                "- serial-port: codex-1 (task task-20261112-134009-cd34) since 2026-11-12 10:00:00, purpose: flashing",
                "- lab: claude-1 (task task-20261112-134008-ab12) since 2026-11-12 10:05:00",
            ]
        );
    }

    #[test]
    fn a_status_with_line_breaks_stays_one_status_of_its_agent() {
        let text = "Active agents:\n\
            \x20 claude-1 — task-20261112-134008-ab12 (agents/claude-1/item-1) pid 4242, status: Reviewing\n\
            Waiting for tests: żółć\n\
            \n\
            Done soon\n\
            \x20 codex-1 — task-20261112-134009-cd34 (agents/codex-1/item-2) pid 77, status: idle\n\
            Reservations:\n\
            No reservations.\n";

        let report = parse_status(text).unwrap();

        let statuses: Vec<_> = report
            .agents
            .iter()
            .map(|agent| (agent.agent.as_str(), agent.status.as_str()))
            .collect();
        assert_eq!(
            statuses,
            [
                ("claude-1", "Reviewing\nWaiting for tests: żółć\n\nDone soon"),
                ("codex-1", "idle")
            ]
        );
    }

    #[test]
    fn a_reservation_with_line_breaks_stays_one_reservation() {
        let text = "Active agents:\n  (none)\nReservations:\n\
            - serial-port: codex-1 (task task-20261112-134009-cd34) since 2026-11-12 10:00:00, purpose: flashing\n\
            the second board\n\
            - lab\n\
            two: claude-1 (task task-20261112-134008-ab12) since 2026-11-12 10:05:00\n";

        let report = parse_status(text).unwrap();

        assert_eq!(
            report.reservations,
            [
                "- serial-port: codex-1 (task task-20261112-134009-cd34) since 2026-11-12 10:00:00, purpose: flashing\nthe second board",
                "- lab\ntwo: claude-1 (task task-20261112-134008-ab12) since 2026-11-12 10:05:00",
            ]
        );
    }

    #[test]
    fn a_line_with_no_record_before_it_is_unexpected() {
        let cases = [
            "Active agents:\nstray\nReservations:\nNo reservations.\n",
            "Active agents:\n  (none)\nReservations:\nstray\n",
        ];
        for text in cases {
            let error = parse_status(text).unwrap_err();

            assert!(
                matches!(
                    error,
                    AgentBusError::Unexpected {
                        command: BusCommand::Status,
                        ..
                    }
                ),
                "{text:?}: {error:?}"
            );
        }
    }

    #[test]
    fn an_agent_whose_record_does_not_parse_is_unexpected_not_part_of_the_agent_before() {
        let first = "  claude-1 — task-20261112-134008-ab12 (agents/claude-1/item-1) pid 4242, status: idle\n";
        let cases = [
            // `agentbus serve` without `--task` and `--branch`: empty task and branch.
            "  codex-1 —  () pid 77, status: idle\n",
            // A task that is no task name.
            "  codex-1 — Not A Task (agents/x) pid 77, status: idle\n",
            // An agent name that is none.
            "  Codex-1 — task-20261112-134009-cd34 (agents/x) pid 77, status: idle\n",
        ];
        for second in cases {
            let text = format!("Active agents:\n{first}{second}Reservations:\nNo reservations.\n");

            let error = parse_status(&text).unwrap_err();

            assert!(
                matches!(
                    error,
                    AgentBusError::Unexpected {
                        command: BusCommand::Status,
                        ..
                    }
                ),
                "{text:?}: {error:?}"
            );
        }
    }

    #[test]
    fn a_status_report_that_is_not_in_the_format_is_unexpected() {
        let cases = [
            "",
            "Reservations:\nNo reservations.\n",
            "Active agents:\n  (none)\n",
            "Active agents:\n  claude-1 — nonsense\nReservations:\nNo reservations.\n",
            "Active agents:\n  Claude-1 — task-20261112-134008-ab12 (agents/x) pid 1, status: s\nReservations:\nNo reservations.\n",
            "Active agents:\n  claude-1 — task-20261112-134008-ab12 (agents/x) pid 0x, status: s\nReservations:\nNo reservations.\n",
        ];
        for text in cases {
            let error = parse_status(text).unwrap_err();

            assert!(
                matches!(
                    error,
                    AgentBusError::Unexpected {
                        command: BusCommand::Status,
                        ..
                    }
                ),
                "{text:?}: {error:?}"
            );
        }
    }

    #[test]
    fn a_checkpoint_key_is_the_kind_and_the_id() {
        let team: TeamId = "team-20261112-134008-ab12".parse().unwrap();
        let task: TaskId = "task-20261112-134008-ab12".parse().unwrap();

        assert_eq!(CheckpointKey::Team(team).to_string(), "team-team-20261112-134008-ab12");
        assert_eq!(CheckpointKey::Task(task).to_string(), "task-task-20261112-134008-ab12");
    }

    #[test]
    fn a_recipient_is_written_the_way_the_bus_reads_it() {
        let team: TeamId = "team-20261112-134008-ab12".parse().unwrap();
        let agent: AgentName = "codex-1".parse().unwrap();

        assert_eq!(Recipient::All.to_string(), "all");
        assert_eq!(Recipient::Agent(agent).to_string(), "codex-1");
        assert_eq!(Recipient::Team(team).to_string(), "team:team-20261112-134008-ab12");
    }

    #[test]
    fn a_field_name_is_letters_digits_and_underscores() {
        for good in ["a", "member", "pause_until", "x9", "A_B"] {
            assert_eq!(good.parse::<FieldName>().unwrap().as_str(), good);
        }
        let long = "a".repeat(65);
        for bad in ["", "a=b", "a b", "żółw", "a-b", long.as_str()] {
            assert_eq!(
                bad.parse::<FieldName>().unwrap_err(),
                InvalidFieldName { value: bad.to_owned() },
                "{bad:?}"
            );
        }
    }

    #[test]
    fn a_board_item_id_is_b_and_a_number_above_zero() {
        for (text, number) in [("B1", 1), ("B12", 12), ("B4294967295", u32::MAX)] {
            let id: BoardItemId = text.parse().unwrap();
            assert_eq!((id.number().get(), id.to_string()), (number, text.to_owned()));
        }
        for bad in ["", "B", "B0", "b1", "1", "B-1", "B1 ", "B01", "B4294967296", "BB1"] {
            assert_eq!(
                bad.parse::<BoardItemId>().unwrap_err(),
                InvalidBoardItemId { value: bad.to_owned() },
                "{bad:?}"
            );
        }
    }

    #[test]
    fn board_item_ids_order_by_number() {
        let mut ids: Vec<BoardItemId> = ["B10", "B2", "B1"].iter().map(|text| text.parse().unwrap()).collect();

        ids.sort();

        let texts: Vec<_> = ids.iter().map(ToString::to_string).collect();
        assert_eq!(texts, ["B1", "B2", "B10"]);
    }

    #[test]
    fn a_decode_error_names_the_command() {
        let error = decode_json::<BusTeam>(BusCommand::TeamGet, "{\"id\": 5}").unwrap_err();

        assert!(
            matches!(
                error,
                AgentBusError::Decode {
                    command: BusCommand::TeamGet,
                    ..
                }
            ),
            "{error:?}"
        );
    }

    #[test]
    fn a_request_reads_its_step_files_check_and_to_do_and_an_old_one_reads_without() {
        let served = r#"{"id":5,"from":"claude-1","from_task":"task-a","step":"2.1","files":["docs/guide.md","docs/count.txt"],
            "check":"test -s docs/count.txt","doing":"Count the headings.","worker":"glm-1","status":"running"}"#;
        let old = r#"{"id":6,"from":"claude-1","from_task":"task-a","request":"look it up","status":"queued"}"#;

        let read: RequestWork = decode_json(BusCommand::HelperGet, served).unwrap();
        let none: RequestWork = decode_json(BusCommand::HelperGet, old).unwrap();

        assert_eq!(read.step, Some("2.1".parse().unwrap()));
        assert_eq!(
            read.files,
            ["docs/guide.md", "docs/count.txt"]
                .map(|path| path.parse::<RepoPath>().expect("a repository path"))
                .to_vec()
        );
        assert_eq!(read.check.as_deref(), Some("test -s docs/count.txt"));
        assert_eq!(read.doing.as_deref(), Some("Count the headings."));
        assert_eq!(none, RequestWork::default());
    }

    #[test]
    fn team_replace_parses_the_replaced_line() {
        let from: AgentName = "claude-1".parse().unwrap();
        let to: AgentName = "deepseek-1".parse().unwrap();
        let captured = captured(exited(0), b"REPLACED claude-1 deepseek-1\n", b"");

        let result = outcome(BusCommand::TeamReplace, captured).unwrap();

        parse_replaced(BusCommand::TeamReplace, &result, &from, &to).unwrap();
    }

    #[test]
    fn team_replace_rejects_an_unexpected_output() {
        let from: AgentName = "claude-1".parse().unwrap();
        let to: AgentName = "deepseek-1".parse().unwrap();
        let captured = captured(exited(0), b"ok\n", b"");

        let result = outcome(BusCommand::TeamReplace, captured).unwrap();

        let err = parse_replaced(BusCommand::TeamReplace, &result, &from, &to).unwrap_err();
        assert!(matches!(
            err,
            AgentBusError::Unexpected {
                command: BusCommand::TeamReplace,
                ..
            }
        ));
    }

    #[test]
    fn team_replace_failure_not_found_is_classified() {
        let captured = captured(exited(3), b"", b"agentbus: no member claude-1 in team t1\n");

        let err = outcome(BusCommand::TeamReplace, captured).unwrap_err();

        assert!(matches!(
            &err,
            AgentBusError::Failed {
                command: BusCommand::TeamReplace,
                class: FailureClass::NotFound,
                ..
            }
        ));
    }

    #[test]
    fn team_add_parses_the_added_line() {
        let agent: AgentName = "deepseek-1".parse().unwrap();
        let captured = captured(exited(0), b"ADDED deepseek-1\n", b"");

        let result = outcome(BusCommand::TeamAdd, captured).unwrap();

        parse_team_added(BusCommand::TeamAdd, &result, &agent).unwrap();
    }

    #[test]
    fn team_add_rejects_an_unexpected_output() {
        let agent: AgentName = "deepseek-1".parse().unwrap();
        let captured = captured(exited(0), b"REPLACED claude-1 deepseek-1\n", b"");

        let result = outcome(BusCommand::TeamAdd, captured).unwrap();

        let err = parse_team_added(BusCommand::TeamAdd, &result, &agent).unwrap_err();
        assert!(matches!(
            err,
            AgentBusError::Unexpected {
                command: BusCommand::TeamAdd,
                ..
            }
        ));
    }

    #[test]
    fn team_add_failure_conflict_is_classified() {
        let captured = captured(exited(6), b"", b"agentbus: deepseek-1 is already a member of team t1\n");

        let err = outcome(BusCommand::TeamAdd, captured).unwrap_err();

        assert!(matches!(
            &err,
            AgentBusError::Failed {
                command: BusCommand::TeamAdd,
                class: FailureClass::Conflict,
                ..
            }
        ));
    }

    #[test]
    fn team_add_rejects_another_agent_in_the_added_line() {
        let agent: AgentName = "deepseek-1".parse().unwrap();
        let captured = captured(exited(0), b"ADDED claude-1\n", b"");

        let result = outcome(BusCommand::TeamAdd, captured).unwrap();

        let err = parse_team_added(BusCommand::TeamAdd, &result, &agent).unwrap_err();
        assert!(matches!(
            err,
            AgentBusError::Unexpected {
                command: BusCommand::TeamAdd,
                ..
            }
        ));
    }

    // Rule: the answer of `helper-rate` ends after the request number; text after it is malformed output.
    #[test]
    fn a_rated_answer_with_text_after_the_number_is_unexpected_output() {
        assert_eq!(parse_rated("rated H1\n").ok(), Some(HelperRated::Rated));
        assert_eq!(parse_rated("kept H12").ok(), Some(HelperRated::Kept));
        assert!(matches!(
            parse_rated("rated H1 garbage"),
            Err(AgentBusError::Unexpected {
                command: BusCommand::HelperRate,
                ..
            })
        ));
    }
}

#[cfg(test)]
#[path = "agentbus/pool_delegation/tests.rs"]
mod pool_delegation_tests;
