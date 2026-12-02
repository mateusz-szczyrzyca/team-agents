//! The shares of a team: each share of an item is waiting, given to a member, answered, returned to the holder or
//! dropped. The transitions are methods of [`Team`](super::Team) in `team/shares.rs`.

#[cfg(test)]
mod tests;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::values::Timestamp;
use crate::ids::{AgentName, TaskId};
use crate::task_list::ShareId;

/// One share of an item and where it stands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShareRecord {
    /// The share this record is about: its item and its place among the item's `Share:` lines.
    id: ShareId,
    /// Where the share stands.
    state: ShareState,
}

impl ShareRecord {
    /// A record of share `id` in `state`.
    #[must_use]
    pub const fn new(id: ShareId, state: ShareState) -> Self {
        Self { id, state }
    }

    /// The share this record is about.
    #[must_use]
    pub const fn id(&self) -> ShareId {
        self.id
    }

    /// Where the share stands.
    #[must_use]
    pub const fn state(&self) -> &ShareState {
        &self.state
    }

    /// Moves the record to the state `next` gives for its current state; `next` returns `None` for a state the move
    /// does not start from, and the move is then refused with [`ShareError::Transition`] and the record is unchanged.
    pub(crate) fn step(&mut self, next: impl FnOnce(&ShareState) -> Option<ShareState>) -> Result<(), ShareError> {
        let Some(state) = next(&self.state) else {
            return Err(ShareError::Transition {
                id: self.id,
                from: self.state.kind(),
            });
        };
        self.state = state;
        Ok(())
    }
}

/// Where a share stands. A share moves from one state to the next only through the methods of a team, and each
/// state is kept in the team's state file until its item ends.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum ShareState {
    /// Open and given to no member; `since` is when the share was opened.
    Waiting {
        /// When the share was opened.
        since: Timestamp,
    },
    /// Given to member `to` in task `task`; `reminded` is set once the member has had its one reminder.
    Given {
        /// The member the share was given to.
        to: AgentName,
        /// The member's task that holds the share.
        task: TaskId,
        /// When the share was given.
        at: Timestamp,
        /// Whether the member has been reminded once after the first period.
        reminded: bool,
    },
    /// Answered by member `by`; the answer is in the share's answer file.
    Answered {
        /// The member that answered.
        by: AgentName,
        /// When the answer was recorded.
        at: Timestamp,
    },
    /// Given back to the holder of the item, who does the share itself, for `why`.
    Returned {
        /// When the share was given back.
        at: Timestamp,
        /// Why the share was given back.
        why: ReturnReason,
    },
    /// Dropped because its item left the phases in which a share is given out.
    Dropped {
        /// When the share was dropped.
        at: Timestamp,
    },
}

impl ShareState {
    /// The kind of this state, without its data.
    #[must_use]
    pub const fn kind(&self) -> ShareKind {
        match self {
            Self::Waiting { .. } => ShareKind::Waiting,
            Self::Given { .. } => ShareKind::Given,
            Self::Answered { .. } => ShareKind::Answered,
            Self::Returned { .. } => ShareKind::Returned,
            Self::Dropped { .. } => ShareKind::Dropped,
        }
    }
}

/// The kind of a [`ShareState`]: the state's name, without its data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShareKind {
    /// [`ShareState::Waiting`].
    Waiting,
    /// [`ShareState::Given`].
    Given,
    /// [`ShareState::Answered`].
    Answered,
    /// [`ShareState::Returned`].
    Returned,
    /// [`ShareState::Dropped`].
    Dropped,
}

impl std::fmt::Display for ShareKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Waiting => "waiting",
            Self::Given => "given",
            Self::Answered => "answered",
            Self::Returned => "returned",
            Self::Dropped => "dropped",
        })
    }
}

/// Why a share was given back to the holder of its item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReturnReason {
    /// No member was free within one period of the round's opening.
    NoFreeMember,
    /// The member did not answer after its second period.
    NotAnswered,
    /// The member's task failed or stopped while it held the share. The daemon does not produce this reason: such a
    /// share goes back to waiting instead, with no event. The variant stays so that a state written with it still loads.
    MemberGone,
}

/// Why a share transition is refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ShareError {
    /// The team records no share with this ID.
    #[error("share {id} is not recorded in the team")]
    Unknown {
        /// The share asked for.
        id: ShareId,
    },
    /// The share is in a state the transition does not start from.
    #[error("share {id} cannot move from {from}")]
    Transition {
        /// The share asked for.
        id: ShareId,
        /// The state the share is in.
        from: ShareKind,
    },
    /// The item has more shares than a share number can name.
    #[error("item {item} has {count} shares, more than a share number can name")]
    TooMany {
        /// The item asked about.
        item: crate::ids::ItemId,
        /// How many `Share:` lines the item has.
        count: usize,
    },
}

impl Serialize for ShareId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for ShareId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

/// An answer of a share that the daemon has not handed to the holder of its item yet. It stays in the state until the bus
/// has taken the chat, so that a restart of the daemon sends the answer again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OwedAnswer {
    /// The share whose answer this is.
    share: ShareId,
    /// The agent the chat goes to: the holder of the item, or the coordinator when no one holds it.
    to: AgentName,
    /// The rendered text of the chat that carries the answer.
    text: String,
}

impl OwedAnswer {
    /// An answer of `share` that goes to `to` as `text`.
    #[must_use]
    pub fn new(share: ShareId, to: AgentName, text: String) -> Self {
        Self { share, to, text }
    }

    /// The share whose answer this is.
    #[must_use]
    pub const fn share(&self) -> ShareId {
        self.share
    }

    /// The agent the chat goes to.
    #[must_use]
    pub const fn to(&self) -> &AgentName {
        &self.to
    }

    /// The rendered text of the chat.
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }
}
