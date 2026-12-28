//! The daemon's global supervisors room, independent of every team bus.
use super::{State, Timestamp};
use crate::config::{InvalidValue, TailscaleLogin};
use crate::ids::{InvalidName, SupervisorName};
use serde::{Deserialize, Serialize};
use std::{fmt, num::NonZeroUsize, str::FromStr};

/// A positive decimal room sequence, written as `M-<n>`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct RoomId(u64);
impl RoomId {
    /// Allocates the first room identifier or the successor of an existing one.
    ///
    /// # Errors
    /// Returns [`InvalidRoomId`] when the sequence has been exhausted.
    pub fn next(after: Option<&Self>) -> Result<Self, InvalidRoomId> {
        after.map_or(0, |id| id.0).checked_add(1).map(Self).ok_or(InvalidRoomId)
    }
}
/// The identifier is not a canonical positive decimal u64 after `M-`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid room identifier")]
pub struct InvalidRoomId;
impl FromStr for RoomId {
    type Err = InvalidRoomId;
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let digits = text.strip_prefix("M-").ok_or(InvalidRoomId)?;
        if digits.starts_with('0') || digits.is_empty() {
            return Err(InvalidRoomId);
        }
        let mut value = 0_u64;
        for byte in digits.bytes() {
            if !byte.is_ascii_digit() {
                return Err(InvalidRoomId);
            }
            value = value
                .checked_mul(10)
                .and_then(|n| n.checked_add(u64::from(byte - b'0')))
                .ok_or(InvalidRoomId)?;
        }
        Ok(Self(value))
    }
}
impl TryFrom<String> for RoomId {
    type Error = InvalidRoomId;
    fn try_from(text: String) -> Result<Self, Self::Error> {
        text.parse()
    }
}
impl fmt::Display for RoomId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "M-{}", self.0)
    }
}
impl From<RoomId> for String {
    fn from(id: RoomId) -> Self {
        id.to_string()
    }
}
/// Authenticated author; a quoted human instruction never changes this identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum RoomAuthor {
    /// A human, optionally identified by the dashboard login.
    Human {
        /// The authenticated web login, absent for the owner CLI.
        login: Option<TailscaleLogin>,
    },
    /// A supervisor identified by its credential.
    Supervisor(SupervisorName),
    /// An entry written by the daemon itself.
    Daemon,
}
/// A room author could not be decoded.
#[derive(Debug, thiserror::Error)]
pub enum InvalidRoomAuthor {
    /// Unknown author prefix.
    #[error("unknown room author")]
    Unknown,
    /// Invalid supervisor name.
    #[error(transparent)]
    Supervisor(#[from] InvalidName),
    /// Invalid dashboard login.
    #[error(transparent)]
    Login(#[from] InvalidValue),
}
impl TryFrom<String> for RoomAuthor {
    type Error = InvalidRoomAuthor;
    fn try_from(text: String) -> Result<Self, Self::Error> {
        match text.as_str() {
            "human" => Ok(Self::Human { login: None }),
            "daemon" => Ok(Self::Daemon),
            other => {
                if let Some(login) = other.strip_prefix("human:") {
                    return Ok(Self::Human {
                        login: Some(login.parse()?),
                    });
                }
                if let Some(name) = other.strip_prefix("supervisor:") {
                    return Ok(Self::Supervisor(name.parse()?));
                }
                Err(InvalidRoomAuthor::Unknown)
            }
        }
    }
}
impl From<RoomAuthor> for String {
    fn from(author: RoomAuthor) -> Self {
        match author {
            RoomAuthor::Human { login: None } => "human".into(),
            RoomAuthor::Human { login: Some(login) } => format!("human:{login}"),
            RoomAuthor::Supervisor(name) => format!("supervisor:{name}"),
            RoomAuthor::Daemon => "daemon".into(),
        }
    }
}
/// A validated supervisor recipient, encoded as `supervisor:<name>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "RoomAuthor", into = "RoomAuthor")]
pub struct RoomRecipient(SupervisorName);
/// Room recipients must identify a supervisor.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("room recipient must be a supervisor")]
pub struct InvalidRoomRecipient;
impl From<SupervisorName> for RoomRecipient {
    fn from(name: SupervisorName) -> Self {
        Self(name)
    }
}
impl TryFrom<RoomAuthor> for RoomRecipient {
    type Error = InvalidRoomRecipient;
    fn try_from(author: RoomAuthor) -> Result<Self, Self::Error> {
        match author {
            RoomAuthor::Supervisor(name) => Ok(Self(name)),
            RoomAuthor::Human { .. } | RoomAuthor::Daemon => Err(InvalidRoomRecipient),
        }
    }
}
impl From<RoomRecipient> for RoomAuthor {
    fn from(recipient: RoomRecipient) -> Self {
        Self::Supervisor(recipient.0)
    }
}
impl RoomRecipient {
    /// The configured supervisor addressed by the human.
    #[must_use]
    pub fn supervisor(&self) -> &SupervisorName {
        &self.0
    }
}
/// The meaning of an entry, independent of its text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoomKind {
    /// A message posted by an author.
    Message,
    /// A supervisor's operation, recorded by the daemon.
    Action,
    /// A turn's progress, recorded by the daemon.
    Turn,
}
/// Room text, at most 16 KiB, including UTF-8 bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct RoomText(String);
/// Room text exceeded its byte limit; the content is deliberately omitted.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("room text exceeds 16384 bytes")]
pub struct InvalidRoomText;
impl TryFrom<String> for RoomText {
    type Error = InvalidRoomText;
    fn try_from(text: String) -> Result<Self, Self::Error> {
        if text.len() > 16 * 1024 {
            return Err(InvalidRoomText);
        }
        Ok(Self(text))
    }
}
impl RoomText {
    /// The text, as supplied or redacted by the daemon.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}
impl From<RoomText> for String {
    fn from(text: RoomText) -> Self {
        text.0
    }
}
/// One entry of the global room.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoomEntry {
    /// Monotonic room identifier.
    pub id: RoomId,
    /// Time the daemon accepted the entry.
    pub at: Timestamp,
    /// The authenticated author.
    pub from: RoomAuthor,
    /// Message, action, or turn progress.
    pub kind: RoomKind,
    /// Bounded text; runtime redacts known credentials before appending.
    pub text: RoomText,
    /// An optional supervisor addressed by the human; absent for a message to everyone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<RoomRecipient>,
    /// Optional earlier message being answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<RoomId>,
}
impl State {
    /// Room entries retained in state, oldest first; empty before first use.
    #[must_use]
    pub fn room(&self) -> &[RoomEntry] {
        match &self.supervision {
            Some(supervision) => &supervision.room,
            None => &[],
        }
    }
    /// The optional queued or running room turn; absent in state written before turns.
    #[must_use]
    pub fn room_turn(&self) -> Option<&crate::decide::turn::Turn> {
        self.supervision
            .as_ref()
            .and_then(|supervision| supervision.turn.as_ref())
    }
    /// Replaces the open room turn without changing retained room entries.
    pub fn set_room_turn(&mut self, turn: Option<crate::decide::turn::Turn>) {
        match turn {
            Some(turn) => self.supervision.get_or_insert_with(RoomState::default).turn = Some(turn),
            None => {
                if let Some(supervision) = &mut self.supervision {
                    supervision.turn = None;
                }
            }
        }
    }
    /// The entry that names the part of the open turn being answered, `None` while no turn is open.
    ///
    /// The daemon keeps the open turn beside the room's entries because a `turn` entry alone does
    /// not say open from finished: closing entries (a pass, a non-answer) are `turn` entries too.
    #[must_use]
    pub fn open_turn(&self) -> Option<&RoomEntry> {
        self.supervision
            .as_ref()
            .and_then(|supervision| supervision.open_turn.as_ref())
    }
    /// Keeps the entry that names the current part of the open turn, or drops it when the turn
    /// (or the daemon's attention) ends: `None` closes the turn.
    pub fn set_open_turn(&mut self, turn: Option<RoomEntry>) {
        self.supervision.get_or_insert_with(RoomState::default).open_turn = turn;
    }
    /// Retains an accepted entry, keeping the newest `keep` entries.
    pub fn record_room(&mut self, entry: RoomEntry, keep: NonZeroUsize) {
        let room = &mut self.supervision.get_or_insert_with(RoomState::default).room;
        room.push(entry);
        room.drain(..room.len().saturating_sub(keep.get()));
    }
}
/// Optional global supervision data, absent from state written before the room.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RoomState {
    /// Recent room entries; absent before the first post.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    room: Vec<RoomEntry>,
    /// The entry the daemon wrote for the part of the open turn; `None` once the turn ends. Optional in
    /// state written before the open turn was tracked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    open_turn: Option<RoomEntry>,
    /// Open turn progress; absent in state written before sequential turns.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    turn: Option<crate::decide::turn::Turn>,
}
#[cfg(test)]
mod tests;
