//! The control protocol: what the CLI and the dashboard say to the daemon, and what it says back, as JSON lines over
//! its Unix socket (see `docs/state.md`).
//!
//! A client sends one [`Request`] per line; the daemon answers each with a [`Response`] and, to a client that
//! subscribed, sends [`Event`]s as the state changes — a [`Frame`] is either. The strict legacy APIs use
//! [`PROTOCOL_VERSION`]; negotiated APIs also accept [`SPLIT_PROTOCOL_VERSION`] for split-aware clients and
//! [`PLAN_PROTOCOL_VERSION`] for plan status snapshots, and [`EXECUTOR_PROTOCOL_VERSION`] for split executors
//! and capability waits.
//! Unsupported tags are refused before the message body is decoded.
//! The types here only describe lines and read and write them; the socket is the daemon's.

mod event;
pub(crate) mod finding_map;
pub mod host_token;
mod reply;
mod request;

#[cfg(test)]
#[path = "protocol/tests.rs"]
mod swap_tests;

#[cfg(test)]
#[path = "protocol/shares_tests.rs"]
mod shares_tests;

#[cfg(test)]
#[path = "protocol/outside_round_tests.rs"]
mod outside_round_tests;

use std::fmt;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

pub use event::{ControlAction, Event, EventKind};
pub use reply::{
    AcceptanceCheck, AcceptanceSummary, AddRefusal, AnsweredQuestion, Failure, FailureKind, ItemCounts, MemberSummary,
    Outcome, PlanStepSummary, ProposalView, Removal, Reply, ResourceHolder, ResourceOutcome, ResourceRunResult,
    ResourceStatus, Response, Returned, ReviewPass, RoundDetail, RoundItem, RoundTask, RunElsewhere, SharedAgent,
    SwapRefusal, TeamSummary, Versions, mark_runs_elsewhere,
};
pub use reply::{Coverage, HistoryEnd, HistoryRun, HistoryUsage};
pub use request::{
    AcceptRequest, AddRequest, AgentList, AgentListError, AnswerInput, AnswerList, AnswerListError, AnswerRequest,
    Client, Command, ControlRequest, ControlToken, GateRequest, HistoryView, HistoryViewRequest, MAX_ANSWERS,
    MAX_RUN_AGENTS, MAX_SAY_BYTES, NotifyRequest, RemoveRequest, Request, RequestId, ResourceRunRequest, RunRequest,
    SayError, SayRequest, SayText, ShowRequest, StatusRequest, SubscribeRequest, SwapRequest, Target, UnholdRequest,
    ViewFormat, ViewZone, WorkerRequestsRequest,
};
pub use request::{HistoryQuery, HistoryRequest, HistoryWindow, RoomRequest, RoomTurnAssignment};

/// The legacy protocol version, retained for strict clients predating split execution.
pub const PROTOCOL_VERSION: u32 = 3;

/// The negotiated protocol version carrying split plans, acknowledgements and part round identities.
pub const SPLIT_PROTOCOL_VERSION: u32 = 4;

/// The negotiated protocol version carrying plan step judgements and settlement states in status and show replies.
pub const PLAN_PROTOCOL_VERSION: u32 = 5;

/// The negotiated version carrying split executors and capability waits.
pub const EXECUTOR_PROTOCOL_VERSION: u32 = 6;

/// The negotiated version carrying the daemon's crate versions on status replies.
pub const VERSIONS_PROTOCOL_VERSION: u32 = 7;

/// The negotiated version carrying the reason a member's task failed, on status replies and team updated events.
pub const FAILED_REASON_PROTOCOL_VERSION: u32 = 8;

/// The negotiated version carrying the swap command and swap refusals.
pub const SWAP_PROTOCOL_VERSION: u32 = 10;

/// The negotiated version carrying the shares of each team on status replies.
pub const SHARES_PROTOCOL_VERSION: u32 = 11;

/// The negotiated version reporting resumed tasks stopped outside an open round.
pub const RESUME_PROTOCOL_VERSION: u32 = 12;

/// The negotiated version carrying [`crate::state::IdleCause`] on member summaries.
pub const IDLE_CAUSE_PROTOCOL_VERSION: u32 = 13;

/// The negotiated version carrying the state of each `[resources.NAME]` on status answers.
pub const RESOURCES_PROTOCOL_VERSION: u32 = 14;

/// The negotiated version carrying the end of a restart drain on status answers.
pub const DRAIN_PROTOCOL_VERSION: u32 = 15;

/// Wire format requested by a client, with metadata limited to the negotiated version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplyFormat {
    /// Version three, readable by clients predating split execution.
    Legacy,
    /// Version four, including split acknowledgements, plans and round identities.
    Split,
    /// Version five, including plan step judgements and status snapshots.
    Plan,
    /// Version six, including split executors and capability waits.
    Executor,
    /// Version seven, including the daemon's crate versions on status replies.
    Versions,
    /// Version eight, including the reason a member's task failed.
    FailedReason,
    /// Version ten, including the swap command and swap refusals.
    Swap,
    /// Version eleven, including the shares of each team.
    Shares,
    /// Version twelve, including outside-round resume results.
    Resume,
    /// Version thirteen, including why a stopped or waiting member is idle.
    IdleCause,
    /// Version fourteen, including the state of each shared device on status answers.
    Resources,
    /// Version fifteen, including the end of a restart drain on status answers.
    Drain,
}

/// Longest line a client may send, in bytes: a task list (1 MiB at most) with room for the rest of the request.
pub const MAX_REQUEST_BYTES: usize = 2 << 20;

/// Longest line the daemon may send, in bytes: a reply that lists teams in full can be large.
pub const MAX_FRAME_BYTES: usize = 32 << 20;

/// The protocol version of a line: written as the number [`PROTOCOL_VERSION`], and only that number is read.
///
/// A type with one value, so that a message of another version cannot be mistaken for one of this.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProtocolVersion;

version_type!(ProtocolVersion, PROTOCOL_VERSION, UnsupportedVersion);

/// A line of a protocol version this build does not speak.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the line has protocol version {found}; this build speaks version {PROTOCOL_VERSION}")]
pub struct UnsupportedVersion {
    /// The version the line declares.
    pub found: u64,
}

/// Why a line could not be read.
#[derive(Debug, thiserror::Error)]
pub enum ProtocolError {
    /// The line is longer than the limit for its direction.
    #[error("the line has {len} bytes; the limit is {max}")]
    TooLong {
        /// The line's length, in bytes.
        len: usize,
        /// The limit.
        max: usize,
    },
    /// The line declares a protocol version this build does not speak.
    #[error(transparent)]
    UnsupportedVersion(#[from] UnsupportedVersion),
    /// The line is not a message: not JSON, a field missing or unknown, or a value that is not valid.
    #[error("the line is not a valid message")]
    Malformed {
        /// The parser's reason, with the column.
        source: serde_json::Error,
    },
}

/// A message could not be written as a line.
#[derive(Debug, thiserror::Error)]
#[error("the message cannot be written as JSON")]
pub struct EncodeError {
    /// What the serializer said.
    #[source]
    source: serde_json::Error,
}

/// A line from the daemon: the answer to a request, or an event of the state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Frame {
    /// The answer to a request.
    Response(Response),
    /// A change of the state, sent to a client that subscribed.
    Event(Event),
}

/// Only the protocol version of a line, read before the rest.
#[derive(Deserialize)]
struct VersionProbe {
    /// The version the line declares.
    protocol: u64,
}

/// Writes `message` as one line ending with a newline; the JSON of a line never contains a newline itself.
fn encode<T: Serialize>(message: &T) -> Result<String, EncodeError> {
    let mut line = serde_json::to_string(message).map_err(|source| EncodeError { source })?;
    line.push('\n');
    Ok(line)
}

/// Reads a line of at most `max` bytes, checking its protocol version before the rest.
fn decode<T: DeserializeOwned>(line: &str, max: usize) -> Result<T, ProtocolError> {
    if line.len() > max {
        return Err(ProtocolError::TooLong { len: line.len(), max });
    }
    let probe: VersionProbe = serde_json::from_str(line).map_err(|source| ProtocolError::Malformed { source })?;
    if probe.protocol != u64::from(PROTOCOL_VERSION) {
        return Err(UnsupportedVersion { found: probe.protocol }.into());
    }
    serde_json::from_str(line).map_err(|source| ProtocolError::Malformed { source })
}

/// Serializes one of the protocol's object-shaped messages with the split-aware version tag.
fn encode_split<T: Serialize>(message: &T) -> Result<String, EncodeError> {
    let mut value = serde_json::to_value(message).map_err(|source| EncodeError { source })?;
    strip_outside_round_reply(&mut value);
    strip_no_tool_metadata(&mut value);
    strip_plan_fields(&mut value);
    strip_executor_fields(&mut value);
    strip_shares_fields(&mut value);
    strip_idle_fields(&mut value);
    if let Some(protocol) = value.get_mut("protocol") {
        *protocol = serde_json::Value::from(SPLIT_PROTOCOL_VERSION);
    }
    encode(&value)
}

/// Serializes one of the protocol's object-shaped messages with the plan-aware version tag.
fn encode_plan<T: Serialize>(message: &T) -> Result<String, EncodeError> {
    let mut value = serde_json::to_value(message).map_err(|source| EncodeError { source })?;
    strip_outside_round_reply(&mut value);
    strip_no_tool_metadata(&mut value);
    strip_executor_fields(&mut value);
    strip_shares_fields(&mut value);
    strip_idle_fields(&mut value);
    if let Some(protocol) = value.get_mut("protocol") {
        *protocol = serde_json::Value::from(PLAN_PROTOCOL_VERSION);
    }
    encode(&value)
}

/// Serializes executor-aware messages for protocol-six clients, stripping fields introduced in protocol seven.
fn encode_executor<T: Serialize>(message: &T) -> Result<String, EncodeError> {
    let mut value = serde_json::to_value(message).map_err(|source| EncodeError { source })?;
    strip_outside_round_reply(&mut value);
    strip_no_tool_metadata(&mut value);
    strip_versions_fields(&mut value);
    strip_shares_fields(&mut value);
    strip_idle_fields(&mut value);
    if let Some(protocol) = value.get_mut("protocol") {
        *protocol = serde_json::Value::from(EXECUTOR_PROTOCOL_VERSION);
    }
    encode(&value)
}

/// Serializes version-seven messages without downgrading their metadata, except the failed reason of protocol eight.
fn encode_versions<T: Serialize>(message: &T) -> Result<String, EncodeError> {
    let mut value = serde_json::to_value(message).map_err(|source| EncodeError { source })?;
    strip_outside_round_reply(&mut value);
    strip_no_tool_metadata(&mut value);
    strip_failed_reason_fields(&mut value);
    strip_shares_fields(&mut value);
    strip_idle_fields(&mut value);
    if let Some(protocol) = value.get_mut("protocol") {
        *protocol = serde_json::Value::from(VERSIONS_PROTOCOL_VERSION);
    }
    encode(&value)
}

/// Serializes protocol-eight messages carrying the failed reason of a member's task.
fn encode_failed_reason<T: Serialize>(message: &T) -> Result<String, EncodeError> {
    let mut value = serde_json::to_value(message).map_err(|source| EncodeError { source })?;
    strip_outside_round_reply(&mut value);
    strip_shares_fields(&mut value);
    strip_idle_fields(&mut value);
    if let Some(protocol) = value.get_mut("protocol") {
        *protocol = serde_json::Value::from(FAILED_REASON_PROTOCOL_VERSION);
    }
    encode(&value)
}

/// Serializes protocol-ten messages carrying the swap command; the shares of a team are removed for clients before
/// protocol eleven.
fn encode_swap<T: Serialize>(message: &T) -> Result<String, EncodeError> {
    let mut value = serde_json::to_value(message).map_err(|source| EncodeError { source })?;
    strip_outside_round_reply(&mut value);
    strip_shares_fields(&mut value);
    strip_idle_fields(&mut value);
    if let Some(protocol) = value.get_mut("protocol") {
        *protocol = serde_json::Value::from(SWAP_PROTOCOL_VERSION);
    }
    encode(&value)
}

/// Serializes protocol-eleven messages, which carry the shares of each team.
fn encode_shares<T: Serialize>(message: &T) -> Result<String, EncodeError> {
    let mut value = serde_json::to_value(message).map_err(|source| EncodeError { source })?;
    strip_outside_round_reply(&mut value);
    strip_idle_fields(&mut value);
    if let Some(protocol) = value.get_mut("protocol") {
        *protocol = serde_json::Value::from(SHARES_PROTOCOL_VERSION);
    }
    encode(&value)
}

/// Serializes protocol twelve without projecting the richer resume reply.
fn encode_resume<T: Serialize>(message: &T) -> Result<String, EncodeError> {
    let mut value = serde_json::to_value(message).map_err(|source| EncodeError { source })?;
    strip_idle_fields(&mut value);
    if let Some(protocol) = value.get_mut("protocol") {
        *protocol = serde_json::Value::from(RESUME_PROTOCOL_VERSION);
    }
    encode(&value)
}

/// Serializes protocol thirteen, carrying [`crate::state::IdleCause`] on member summaries.
fn encode_idle_cause<T: Serialize>(message: &T) -> Result<String, EncodeError> {
    let mut value = serde_json::to_value(message).map_err(|source| EncodeError { source })?;
    if let Some(protocol) = value.get_mut("protocol") {
        *protocol = serde_json::Value::from(IDLE_CAUSE_PROTOCOL_VERSION);
    }
    encode(&value)
}

/// Serializes protocol fourteen, carrying the state of each shared device on status answers.
fn encode_resources<T: Serialize>(message: &T) -> Result<String, EncodeError> {
    let mut value = serde_json::to_value(message).map_err(|source| EncodeError { source })?;
    if let Some(protocol) = value.get_mut("protocol") {
        *protocol = serde_json::Value::from(RESOURCES_PROTOCOL_VERSION);
    }
    encode(&value)
}

/// Serializes protocol fifteen, carrying the end of a restart drain on status answers.
fn encode_drain<T: Serialize>(message: &T) -> Result<String, EncodeError> {
    let mut value = serde_json::to_value(message).map_err(|source| EncodeError { source })?;
    if let Some(protocol) = value.get_mut("protocol") {
        *protocol = serde_json::Value::from(DRAIN_PROTOCOL_VERSION);
    }
    encode(&value)
}

/// Projects only the resume result for strict clients that predate protocol twelve.
fn strip_outside_round_reply(value: &mut serde_json::Value) -> bool {
    let Some(reply) = value
        .pointer_mut("/result/reply")
        .and_then(serde_json::Value::as_object_mut)
    else {
        return false;
    };
    if reply.get("kind").and_then(serde_json::Value::as_str) != Some("resumed_outside_round") {
        return false;
    }
    reply.insert("kind".into(), serde_json::Value::from("applied"));
    reply.remove("outside");
    true
}

/// Checks the wire boundary before decoding a supported format into the shared domain types.
#[expect(
    clippy::too_many_lines,
    reason = "one arm per protocol version, each a few lines: the arms of the versions are read together"
)]
fn decode_negotiated<T: DeserializeOwned>(line: &str, max: usize) -> Result<(T, ReplyFormat), ProtocolError> {
    if line.len() > max {
        return Err(ProtocolError::TooLong { len: line.len(), max });
    }
    let probe: VersionProbe = serde_json::from_str(line).map_err(|source| ProtocolError::Malformed { source })?;
    match probe.protocol {
        version if version == u64::from(PROTOCOL_VERSION) => {
            decode(line, max).map(|message| (message, ReplyFormat::Legacy))
        }
        version if version == u64::from(SPLIT_PROTOCOL_VERSION) => {
            let mut value: serde_json::Value =
                serde_json::from_str(line).map_err(|source| ProtocolError::Malformed { source })?;
            if let Some(protocol) = value.get_mut("protocol") {
                *protocol = serde_json::Value::from(PROTOCOL_VERSION);
            }
            serde_json::from_value(value)
                .map(|message| (message, ReplyFormat::Split))
                .map_err(|source| ProtocolError::Malformed { source })
        }
        version if version == u64::from(PLAN_PROTOCOL_VERSION) => {
            let mut value: serde_json::Value =
                serde_json::from_str(line).map_err(|source| ProtocolError::Malformed { source })?;
            if let Some(protocol) = value.get_mut("protocol") {
                *protocol = serde_json::Value::from(PROTOCOL_VERSION);
            }
            serde_json::from_value(value)
                .map(|message| (message, ReplyFormat::Plan))
                .map_err(|source| ProtocolError::Malformed { source })
        }
        version if version == u64::from(EXECUTOR_PROTOCOL_VERSION) => {
            let mut value: serde_json::Value =
                serde_json::from_str(line).map_err(|source| ProtocolError::Malformed { source })?;
            if let Some(protocol) = value.get_mut("protocol") {
                *protocol = serde_json::Value::from(PROTOCOL_VERSION);
            }
            serde_json::from_value(value)
                .map(|message| (message, ReplyFormat::Executor))
                .map_err(|source| ProtocolError::Malformed { source })
        }
        version if version == u64::from(VERSIONS_PROTOCOL_VERSION) => {
            let mut value: serde_json::Value =
                serde_json::from_str(line).map_err(|source| ProtocolError::Malformed { source })?;
            if let Some(protocol) = value.get_mut("protocol") {
                *protocol = serde_json::Value::from(PROTOCOL_VERSION);
            }
            serde_json::from_value(value)
                .map(|message| (message, ReplyFormat::Versions))
                .map_err(|source| ProtocolError::Malformed { source })
        }
        version if version == u64::from(FAILED_REASON_PROTOCOL_VERSION) => {
            let mut value: serde_json::Value =
                serde_json::from_str(line).map_err(|source| ProtocolError::Malformed { source })?;
            if let Some(protocol) = value.get_mut("protocol") {
                *protocol = serde_json::Value::from(PROTOCOL_VERSION);
            }
            serde_json::from_value(value)
                .map(|message| (message, ReplyFormat::FailedReason))
                .map_err(|source| ProtocolError::Malformed { source })
        }
        version if version == u64::from(SWAP_PROTOCOL_VERSION) => {
            let mut value: serde_json::Value =
                serde_json::from_str(line).map_err(|source| ProtocolError::Malformed { source })?;
            if let Some(protocol) = value.get_mut("protocol") {
                *protocol = serde_json::Value::from(PROTOCOL_VERSION);
            }
            serde_json::from_value(value)
                .map(|message| (message, ReplyFormat::Swap))
                .map_err(|source| ProtocolError::Malformed { source })
        }
        version if version == u64::from(SHARES_PROTOCOL_VERSION) => {
            let mut value: serde_json::Value =
                serde_json::from_str(line).map_err(|source| ProtocolError::Malformed { source })?;
            if let Some(protocol) = value.get_mut("protocol") {
                *protocol = serde_json::Value::from(PROTOCOL_VERSION);
            }
            serde_json::from_value(value)
                .map(|message| (message, ReplyFormat::Shares))
                .map_err(|source| ProtocolError::Malformed { source })
        }
        version if version == u64::from(RESUME_PROTOCOL_VERSION) => {
            let mut value: serde_json::Value =
                serde_json::from_str(line).map_err(|source| ProtocolError::Malformed { source })?;
            if let Some(protocol) = value.get_mut("protocol") {
                *protocol = serde_json::Value::from(PROTOCOL_VERSION);
            }
            serde_json::from_value(value)
                .map(|message| (message, ReplyFormat::Resume))
                .map_err(|source| ProtocolError::Malformed { source })
        }
        version if version == u64::from(IDLE_CAUSE_PROTOCOL_VERSION) => {
            let mut value: serde_json::Value =
                serde_json::from_str(line).map_err(|source| ProtocolError::Malformed { source })?;
            if let Some(protocol) = value.get_mut("protocol") {
                *protocol = serde_json::Value::from(PROTOCOL_VERSION);
            }
            serde_json::from_value(value)
                .map(|message| (message, ReplyFormat::IdleCause))
                .map_err(|source| ProtocolError::Malformed { source })
        }
        version if version == u64::from(RESOURCES_PROTOCOL_VERSION) => {
            let mut value: serde_json::Value =
                serde_json::from_str(line).map_err(|source| ProtocolError::Malformed { source })?;
            if let Some(protocol) = value.get_mut("protocol") {
                *protocol = serde_json::Value::from(PROTOCOL_VERSION);
            }
            serde_json::from_value(value)
                .map(|message| (message, ReplyFormat::Resources))
                .map_err(|source| ProtocolError::Malformed { source })
        }
        version if version == u64::from(DRAIN_PROTOCOL_VERSION) => {
            let mut value: serde_json::Value =
                serde_json::from_str(line).map_err(|source| ProtocolError::Malformed { source })?;
            if let Some(protocol) = value.get_mut("protocol") {
                *protocol = serde_json::Value::from(PROTOCOL_VERSION);
            }
            serde_json::from_value(value)
                .map(|message| (message, ReplyFormat::Drain))
                .map_err(|source| ProtocolError::Malformed { source })
        }
        found => Err(UnsupportedVersion { found }.into()),
    }
}

/// Removes fields unknown to protocol-three clients, retaining their ordinary frame encoding.
fn strip_split_fields(value: &mut serde_json::Value) -> bool {
    match value {
        serde_json::Value::Object(object) => {
            let mut changed = false;
            for key in [
                "daemon_versions",
                "short_desc",
                "split",
                "splits",
                "part",
                "part_assignments",
                "tier_waits",
                "tier_questions",
                "task_plans",
                "failed_reason",
                "shares",
                "idle",
                "start_hold",
                "acceptance",
                "stages",
                "drain_until",
            ] {
                changed |= object.remove(key).is_some();
            }
            for nested in object.values_mut() {
                changed |= strip_split_fields(nested);
            }
            changed
        }
        serde_json::Value::Array(values) => {
            let mut changed = false;
            for nested in values {
                changed |= strip_split_fields(nested);
            }
            changed
        }
        serde_json::Value::Null
        | serde_json::Value::Bool(_)
        | serde_json::Value::Number(_)
        | serde_json::Value::String(_) => false,
    }
}

/// Removes plan fields unknown to protocol three and four clients.
fn strip_plan_fields(value: &mut serde_json::Value) -> bool {
    match value {
        serde_json::Value::Object(object) => {
            let mut changed = object.remove("task_plans").is_some();
            for nested in object.values_mut() {
                changed |= strip_plan_fields(nested);
            }
            changed
        }
        serde_json::Value::Array(values) => {
            let mut changed = false;
            for nested in values {
                changed |= strip_plan_fields(nested);
            }
            changed
        }
        serde_json::Value::Null
        | serde_json::Value::Bool(_)
        | serde_json::Value::Number(_)
        | serde_json::Value::String(_) => false,
    }
}

/// Removes metadata introduced by protocol six from older negotiated formats: the executor fields and the versions of
/// the daemon, which only the answers to a status request carry.
fn strip_executor_fields(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(object) => {
            object.retain(|key, _| {
                key != "part_assignments"
                    && key != "tier_waits"
                    && key != "tier_questions"
                    && key != "short_desc"
                    && key != "daemon_versions"
                    && key != "failed_reason"
            });
            for nested in object.values_mut() {
                strip_executor_fields(nested);
            }
        }
        serde_json::Value::Array(values) => {
            for nested in values {
                strip_executor_fields(nested);
            }
        }
        serde_json::Value::Null
        | serde_json::Value::Bool(_)
        | serde_json::Value::Number(_)
        | serde_json::Value::String(_) => {}
    }
}

/// Removes metadata introduced by protocol seven from protocol-six replies.
fn strip_versions_fields(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(object) => {
            object.remove("daemon_versions");
            object.remove("failed_reason");
            for nested in object.values_mut() {
                strip_versions_fields(nested);
            }
        }
        serde_json::Value::Array(values) => {
            for nested in values {
                strip_versions_fields(nested);
            }
        }
        serde_json::Value::Null
        | serde_json::Value::Bool(_)
        | serde_json::Value::Number(_)
        | serde_json::Value::String(_) => {}
    }
}

/// Removes the shares of each team, which only protocol-eleven clients read, from replies to older clients.
fn strip_shares_fields(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(object) => {
            object.remove("shares");
            for nested in object.values_mut() {
                strip_shares_fields(nested);
            }
        }
        serde_json::Value::Array(values) => {
            for nested in values {
                strip_shares_fields(nested);
            }
        }
        serde_json::Value::Null
        | serde_json::Value::Bool(_)
        | serde_json::Value::Number(_)
        | serde_json::Value::String(_) => {}
    }
}

/// Removes the failed reason of protocol eight from replies to older clients.
fn strip_failed_reason_fields(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(object) => {
            object.remove("failed_reason");
            for nested in object.values_mut() {
                strip_failed_reason_fields(nested);
            }
        }
        serde_json::Value::Array(values) => {
            for nested in values {
                strip_failed_reason_fields(nested);
            }
        }
        serde_json::Value::Null
        | serde_json::Value::Bool(_)
        | serde_json::Value::Number(_)
        | serde_json::Value::String(_) => {}
    }
}

/// Removes the `idle` cause of protocol thirteen and the fields that only the current format carries from replies to
/// older clients.
fn strip_idle_fields(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(object) => {
            object.remove("idle");
            object.remove("start_hold");
            object.remove("acceptance");
            object.remove("stages");
            for nested in object.values_mut() {
                strip_idle_fields(nested);
            }
        }
        serde_json::Value::Array(values) => {
            for nested in values {
                strip_idle_fields(nested);
            }
        }
        serde_json::Value::Null
        | serde_json::Value::Bool(_)
        | serde_json::Value::Number(_)
        | serde_json::Value::String(_) => {}
    }
}

/// Projects protocol-eight run metadata out of replies to strict older clients.
fn strip_no_tool_metadata(value: &mut serde_json::Value) -> bool {
    match value {
        serde_json::Value::Object(object) => {
            let mut changed = object.remove("used_tool").is_some();
            if object
                .get("renewals")
                .and_then(|renewals| renewals.get("reason"))
                .and_then(serde_json::Value::as_str)
                == Some("no_tool_call")
            {
                changed |= object.remove("renewals").is_some();
            }
            for nested in object.values_mut() {
                changed |= strip_no_tool_metadata(nested);
            }
            changed
        }
        serde_json::Value::Array(values) => {
            let mut changed = false;
            for nested in values {
                changed |= strip_no_tool_metadata(nested);
            }
            changed
        }
        serde_json::Value::Null
        | serde_json::Value::Bool(_)
        | serde_json::Value::Number(_)
        | serde_json::Value::String(_) => false,
    }
}

impl Frame {
    /// Whether this is a history answer, whose rows, runs, steps, usage and rendered text no older format strips.
    fn is_history_reply(&self) -> bool {
        matches!(
            self,
            Self::Response(response)
                if matches!(&response.result, Outcome::Ok { reply: Reply::History { .. } | Reply::HistoryText { .. } })
        )
    }
    /// The frame as one line ending with a newline.
    ///
    /// # Errors
    /// [`EncodeError`] when the serializer fails.
    pub fn to_line(&self) -> Result<String, EncodeError> {
        if self.is_history_reply() {
            return encode(self);
        }
        if let Self::Response(Response {
            id,
            result: Outcome::Ok {
                reply: Reply::Team { team },
            },
            ..
        }) = self
            && !team.splits().is_empty()
        {
            return encode(&Self::Response(Response::error(
                *id,
                Failure {
                    kind: FailureKind::Invalid,
                    message: "showing a split team requires protocol 4".into(),
                },
            )));
        }
        let mut legacy = serde_json::to_value(self).map_err(|source| EncodeError { source })?;
        let resume_changed = strip_outside_round_reply(&mut legacy);
        let changed = strip_no_tool_metadata(&mut legacy) || resume_changed;
        if strip_split_fields(&mut legacy) || changed {
            encode(&legacy)
        } else {
            encode(self)
        }
    }

    /// Encodes a frame in the format requested by its recipient.
    ///
    /// # Errors
    /// [`EncodeError`] when serialization fails.
    pub fn to_line_for(&self, format: ReplyFormat) -> Result<String, EncodeError> {
        if self.is_history_reply() {
            return encode(self);
        }
        // Only protocol 14 and later carry the shared devices: an older client would refuse the field, so it is left
        // out.
        if !matches!(format, ReplyFormat::Resources | ReplyFormat::Drain)
            && let Self::Response(response) = self
            && !response.resources.is_empty()
        {
            let mut without = response.clone();
            without.resources.clear();
            return Self::Response(without).to_line_for(format);
        }
        // Only protocol 15 carries the end of a restart drain: an older client would refuse the field, so it is left out.
        if format != ReplyFormat::Drain
            && let Self::Response(response) = self
            && response.drain_until.is_some()
        {
            let mut without = response.clone();
            without.drain_until = None;
            return Self::Response(without).to_line_for(format);
        }
        match format {
            ReplyFormat::Legacy => self.to_line(),
            ReplyFormat::Split => encode_split(self),
            ReplyFormat::Plan => encode_plan(self),
            ReplyFormat::Executor => encode_executor(self),
            ReplyFormat::Versions => encode_versions(self),
            ReplyFormat::FailedReason => encode_failed_reason(self),
            ReplyFormat::Swap => encode_swap(self),
            ReplyFormat::Shares => encode_shares(self),
            ReplyFormat::Resume => encode_resume(self),
            ReplyFormat::IdleCause => encode_idle_cause(self),
            ReplyFormat::Resources => encode_resources(self),
            ReplyFormat::Drain => encode_drain(self),
        }
    }

    /// Reads a frame from a daemon supporting either legacy or split-aware clients.
    ///
    /// # Errors
    /// [`ProtocolError`] for an oversized, malformed or unsupported frame.
    pub fn from_line_negotiated(line: &str) -> Result<Self, ProtocolError> {
        decode_negotiated(line, MAX_FRAME_BYTES).map(|(frame, _format)| frame)
    }

    /// Reads a frame from a daemon supporting either legacy or split-aware clients, and returns the format its
    /// protocol version declares.
    ///
    /// # Errors
    /// [`ProtocolError`] for an oversized, malformed or unsupported frame.
    pub fn from_line_negotiated_with_format(line: &str) -> Result<(Self, ReplyFormat), ProtocolError> {
        decode_negotiated(line, MAX_FRAME_BYTES)
    }

    /// Reads a line the daemon sent.
    ///
    /// # Errors
    /// [`ProtocolError`]: the line is over [`MAX_FRAME_BYTES`], declares another protocol version (checked first), or
    /// is not a valid frame.
    pub fn from_line(line: &str) -> Result<Self, ProtocolError> {
        decode(line, MAX_FRAME_BYTES)
    }
}

impl fmt::Display for ProtocolVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{PROTOCOL_VERSION}")
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::protocol::{EventKind, Reply};
    use crate::state::fixtures::{at, team_id};

    /// A request line with the given body after the version, id and client.
    fn request_line(body: &str) -> String {
        format!("{{\"protocol\":3,\"id\":7,\"client\":{{\"kind\":\"cli\"}},\"request\":{body}}}")
    }

    /// The protocol version of every message of this build.
    #[test]
    fn the_protocol_version_is_three_and_is_written_as_a_number() {
        assert_eq!(PROTOCOL_VERSION, 3);
        assert_eq!(serde_json::to_value(ProtocolVersion).unwrap(), json!(3));
        assert_eq!(ProtocolVersion.to_string(), "3");
        serde_json::from_value::<ProtocolVersion>(json!(3)).unwrap();
        for bad in [
            json!(0),
            json!(1),
            json!(u64::MAX),
            json!(-1),
            json!("2"),
            json!(1.5),
            json!(null),
        ] {
            let err = serde_json::from_value::<ProtocolVersion>(bad.clone()).unwrap_err();

            assert_eq!(err.classify(), serde_json::error::Category::Data, "{bad}");
        }
    }

    #[test]
    fn a_request_is_one_line_ending_with_a_newline_with_the_version_first() {
        let request = Request::new(
            RequestId(7),
            Client::Cli,
            Command::Status(StatusRequest { target: None }),
        );

        let line = request.to_line().unwrap();

        assert_eq!(line, format!("{}\n", request_line("{\"command\":\"status\"}")));
        assert_eq!(Request::from_line(&line).unwrap(), request);
    }

    #[test]
    fn a_line_may_end_with_a_newline_or_a_carriage_return_and_a_newline_or_nothing() {
        let body = request_line("{\"command\":\"status\"}");

        for line in [body.clone(), format!("{body}\n"), format!("{body}\r\n")] {
            Request::from_line(&line).unwrap();
        }
    }

    #[test]
    fn text_with_newlines_stays_on_one_line() {
        let text = SayText::try_from(String::from("first\nsecond\r\nthird")).unwrap();
        let request = Request::new(
            RequestId(1),
            Client::Cli,
            Command::Say(SayRequest {
                target: Target::Team(team_id(1)),
                text,
            }),
        );

        let line = request.to_line().unwrap();

        assert_eq!(line.matches('\n').count(), 1);
        assert!(line.ends_with('\n'));
        assert_eq!(Request::from_line(&line).unwrap(), request);
    }

    #[test]
    fn a_line_of_another_protocol_version_is_refused_with_that_version_whatever_else_it_says() {
        for (line, found) in [
            (
                "{\"protocol\":1,\"id\":1,\"client\":{\"kind\":\"cli\"},\"request\":{\"command\":\"status\"}}",
                1,
            ),
            ("{\"protocol\":0}", 0),
            ("{\"protocol\":18446744073709551615}", u64::MAX),
            ("{\"protocol\":4,\"request\":{\"command\":\"warp\",\"speed\":9}}", 4),
            ("{\"id\":1,\"protocol\":4,\"anything\":[1,2,3]}", 4),
        ] {
            let request = Request::from_line(line).unwrap_err();
            let frame = Frame::from_line(line).unwrap_err();

            assert!(
                matches!(&request, ProtocolError::UnsupportedVersion(UnsupportedVersion { found: f }) if *f == found),
                "{line}: {request:?}"
            );
            assert!(
                matches!(&frame, ProtocolError::UnsupportedVersion(UnsupportedVersion { found: f }) if *f == found),
                "{line}: {frame:?}"
            );
        }
    }

    #[test]
    fn a_line_without_a_usable_version_or_not_json_is_malformed() {
        for line in [
            "",
            "  ",
            "not json",
            "[]",
            "null",
            "{}",
            "{\"id\":1}",
            "{\"protocol\":\"2\"}",
            "{\"protocol\":-1}",
            "{\"protocol\":3.0}",
            "{\"protocol\":null}",
            "{\"protocol\":3}",
            "{\"protocol\":3,\"id\":1,\"client\":{\"kind\":\"cli\"},\"request\":{\"command\":\"status\"}} trailing",
        ] {
            let request = Request::from_line(line).unwrap_err();
            let frame = Frame::from_line(line).unwrap_err();

            assert!(
                matches!(request, ProtocolError::Malformed { .. }),
                "{line:?}: {request:?}"
            );
            assert!(matches!(frame, ProtocolError::Malformed { .. }), "{line:?}: {frame:?}");
        }
    }

    #[test]
    fn a_request_that_is_not_one_of_the_commands_is_malformed() {
        for body in [
            "{\"command\":\"reboot\"}",
            "{}",
            "{\"command\":5}",
            "{\"command\":\"status\",\"extra\":1}",
            "{\"command\":\"stop\"}",
            "{\"command\":\"stop\",\"target\":{}}",
            "{\"command\":\"stop\",\"target\":{\"agent\":\"codex-1\"}}",
            "{\"command\":\"stop\",\"target\":{\"team\":\"task-20261111-153001-k3x9\"}}",
            "{\"command\":\"stop\",\"target\":{\"task\":\"team-20261111-153001-t5m8\"}}",
        ] {
            let err = Request::from_line(&request_line(body)).unwrap_err();

            assert!(matches!(err, ProtocolError::Malformed { .. }), "{body}: {err:?}");
        }
        for line in [
            "{\"protocol\":3,\"client\":{\"kind\":\"cli\"},\"request\":{\"command\":\"status\"}}",
            "{\"protocol\":3,\"id\":1,\"request\":{\"command\":\"status\"}}",
            "{\"protocol\":3,\"id\":1,\"client\":{\"kind\":\"cli\"}}",
            "{\"protocol\":3,\"id\":1,\"client\":{\"kind\":\"robot\"},\"request\":{\"command\":\"status\"}}",
            "{\"protocol\":3,\"id\":-1,\"client\":{\"kind\":\"cli\"},\"request\":{\"command\":\"status\"}}",
            "{\"protocol\":3,\"id\":1,\"client\":{\"kind\":\"cli\"},\"request\":{\"command\":\"status\"},\"extra\":1}",
        ] {
            let err = Request::from_line(line).unwrap_err();

            assert!(matches!(err, ProtocolError::Malformed { .. }), "{line}: {err:?}");
        }
    }

    #[test]
    fn a_malformed_line_keeps_the_parsers_reason_as_its_source() {
        let err = Request::from_line("{\"protocol\":3}").unwrap_err();

        let source = std::error::Error::source(&err).expect("a source");

        assert!(source.to_string().contains("missing field"), "{source}");
    }

    #[test]
    fn a_line_over_the_limit_is_refused_before_it_is_read() {
        let request = " ".repeat(MAX_REQUEST_BYTES + 1);
        let frame = " ".repeat(MAX_FRAME_BYTES + 1);

        let too_long_request = Request::from_line(&request).unwrap_err();
        let too_long_frame = Frame::from_line(&frame).unwrap_err();

        assert!(
            matches!(too_long_request, ProtocolError::TooLong { len, max } if len == MAX_REQUEST_BYTES + 1 && max == MAX_REQUEST_BYTES)
        );
        assert!(
            matches!(too_long_frame, ProtocolError::TooLong { len, max } if len == MAX_FRAME_BYTES + 1 && max == MAX_FRAME_BYTES)
        );
        // A request line is not a frame the daemon would send, and a client may send what a frame could hold.
        assert!(matches!(
            Frame::from_line(&request).unwrap_err(),
            ProtocolError::Malformed { .. }
        ));
    }

    #[test]
    fn a_line_of_exactly_the_limit_is_read() {
        let request = request_line("{\"command\":\"status\"}");
        let padded = format!("{request}{}", " ".repeat(MAX_REQUEST_BYTES - request.len()));
        let frame = Frame::Response(Response::ok(RequestId(3), Reply::Subscribed { teams: vec![] }))
            .to_line()
            .unwrap();
        let padded_frame = format!("{frame}{}", " ".repeat(MAX_FRAME_BYTES - frame.len()));

        assert_eq!(padded.len(), MAX_REQUEST_BYTES);
        assert_eq!(padded_frame.len(), MAX_FRAME_BYTES);
        Request::from_line(&padded).unwrap();
        Frame::from_line(&padded_frame).unwrap();
    }

    #[test]
    fn a_task_list_of_the_largest_size_fits_in_a_request_line() {
        let list = format!("{}\n", "x".repeat(crate::task_list::MAX_TASK_LIST_BYTES - 1));
        let text = crate::state::TaskListText::new(list).unwrap();
        let request = Request::new(
            RequestId(1),
            Client::Cli,
            Command::Run(RunRequest {
                allow_unpushed_base: false,
                repo: "team-agents".parse().unwrap(),
                checkout: "/home/u/team-agents".parse().unwrap(),
                agents: AgentList::try_from(vec!["codex-1".parse().unwrap()]).unwrap(),
                task_list: text,
                coordinator: None,
                merge: crate::state::MergeMode::Autopilot,
            }),
        );

        let line = request.to_line().unwrap();

        assert!(line.len() <= MAX_REQUEST_BYTES, "{}", line.len());
        assert_eq!(Request::from_line(&line).unwrap(), request);
    }

    // ---- frames -------------------------------------------------------------------------------------------------

    #[test]
    fn a_response_and_an_event_are_told_apart_by_their_type() {
        let response = Frame::Response(Response::ok(RequestId(3), Reply::Subscribed { teams: vec![] }));
        let event = Frame::Event(Event::new(at(0), EventKind::TeamStarted { team: team_id(1) }));

        let response_line = response.to_line().unwrap();
        let event_line = event.to_line().unwrap();

        assert_eq!(
            response_line,
            "{\"type\":\"response\",\"protocol\":3,\"id\":3,\"result\":{\"status\":\"ok\",\"reply\":{\"kind\":\"subscribed\",\"teams\":[]}}}\n"
        );
        assert_eq!(
            event_line,
            "{\"type\":\"event\",\"protocol\":3,\"at\":\"2026-11-11T19:15:00Z\",\"event\":{\"kind\":\"team_started\",\"team\":\"team-20261111-153001-t5m8\"}}\n"
        );
        assert_eq!(Frame::from_line(&response_line).unwrap(), response);
        assert_eq!(Frame::from_line(&event_line).unwrap(), event);
    }

    #[test]
    fn a_frame_of_an_unknown_type_is_malformed() {
        for line in [
            "{\"type\":\"request\",\"protocol\":3}",
            "{\"protocol\":3,\"id\":3,\"result\":{\"status\":\"ok\",\"reply\":{\"kind\":\"subscribed\"}}}",
            "{\"type\":\"response\",\"protocol\":3,\"id\":3}",
        ] {
            let err = Frame::from_line(line).unwrap_err();

            assert!(matches!(err, ProtocolError::Malformed { .. }), "{line}: {err:?}");
        }
    }

    #[test]
    fn history_usage_keeps_its_named_fields_on_the_wire() {
        use crate::cli::RunUsage;

        let usage = RunUsage {
            first_context: Some(10),
            last_context: Some(20),
            tokens_written: Some(30),
            cost_usd: Some(0.5),
        };
        let wire = serde_json::to_value(HistoryUsage::from(usage)).unwrap();
        assert_eq!(
            wire,
            json!({
                "first_context": 10,
                "last_context": 20,
                "tokens_written": 30,
                "cost_usd_bits": 0.5_f64.to_bits(),
            })
        );
        let back: HistoryUsage = serde_json::from_value(wire).unwrap();
        assert_eq!(RunUsage::from(back), usage);
    }

    #[test]
    fn history_rows_keep_their_structured_fields_in_every_format() {
        use std::collections::BTreeMap;
        use std::num::NonZeroU64;

        use crate::log::{HistoryRow, LogEvent, LogLevel};

        let fields: BTreeMap<String, serde_json::Value> =
            serde_json::from_value(json!({"part": "1.2", "nested": {"used_tool": true}})).unwrap();
        let row = HistoryRow {
            id: 1,
            first_at: at(0),
            at: at(0),
            level: LogLevel::Info,
            event: LogEvent::SupervisorRequested,
            module: "test".into(),
            team: None,
            rounds: vec![],
            task: None,
            run: None,
            message: "message".into(),
            fields: fields.clone(),
            count: NonZeroU64::new(1).unwrap(),
            cut: String::new(),
        };
        let frame = Frame::Response(Response::ok(
            RequestId(1),
            Reply::History {
                rows: vec![row],
                runs: vec![],
                steps: vec![],
                usage: BTreeMap::new(),
                continuation: None,
            },
        ));
        for format in [
            ReplyFormat::Legacy,
            ReplyFormat::Split,
            ReplyFormat::Plan,
            ReplyFormat::Executor,
            ReplyFormat::Versions,
            ReplyFormat::FailedReason,
            ReplyFormat::Swap,
            ReplyFormat::Shares,
            ReplyFormat::Resume,
            ReplyFormat::IdleCause,
            ReplyFormat::Resources,
        ] {
            let line = frame.to_line_for(format).unwrap();
            let read = Frame::from_line_negotiated(&line).unwrap();
            assert_eq!(read, frame, "format {format:?}: {line}");
        }
    }
}
