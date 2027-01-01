//! The persisted proposals of the global supervisors room: a supervisor's command offered to the room, its reason
//! and the votes on it.
use super::room::{RoomAuthor, RoomText};
use super::{State, Timestamp};
use crate::ids::SupervisorName;
use crate::protocol::Command;
use serde::{Deserialize, Serialize};
use std::{fmt, str::FromStr};

/// A positive decimal proposal sequence, written as `P-<n>`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ProposalId(u64);
impl ProposalId {
    /// Allocates the first proposal identifier or the successor of an existing one.
    ///
    /// # Errors
    /// Returns [`InvalidProposalId`] when the sequence has been exhausted.
    pub fn next(after: Option<&Self>) -> Result<Self, InvalidProposalId> {
        after
            .map_or(0, |id| id.0)
            .checked_add(1)
            .map(Self)
            .ok_or(InvalidProposalId)
    }
}
/// A proposal identifier is not a canonical positive decimal u64 after `P-`, or its sequence is exhausted.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid proposal identifier or exhausted proposal sequence")]
pub struct InvalidProposalId;
impl FromStr for ProposalId {
    type Err = InvalidProposalId;
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let digits = text.strip_prefix("P-").ok_or(InvalidProposalId)?;
        if digits.starts_with('0') || digits.is_empty() {
            return Err(InvalidProposalId);
        }
        let mut value = 0_u64;
        for byte in digits.bytes() {
            if !byte.is_ascii_digit() {
                return Err(InvalidProposalId);
            }
            value = value
                .checked_mul(10)
                .and_then(|n| n.checked_add(u64::from(byte - b'0')))
                .ok_or(InvalidProposalId)?;
        }
        Ok(Self(value))
    }
}
impl TryFrom<String> for ProposalId {
    type Error = InvalidProposalId;
    fn try_from(text: String) -> Result<Self, Self::Error> {
        text.parse()
    }
}
impl fmt::Display for ProposalId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "P-{}", self.0)
    }
}
impl From<ProposalId> for String {
    fn from(id: ProposalId) -> Self {
        id.to_string()
    }
}
/// One vote on a proposal, with the words of its author.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Vote {
    /// The authenticated author of the vote.
    pub by: RoomAuthor,
    /// Whether the author is for the proposal.
    pub yes: bool,
    /// The author's words, limited to 16 KiB of UTF-8 text.
    pub reason: RoomText,
    /// Time the daemon accepted the vote.
    pub at: Timestamp,
}
/// A supervisor's command offered to the room, with the votes on it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Proposal {
    /// Monotonic proposal identifier.
    pub id: ProposalId,
    /// The supervisor who made the proposal.
    pub by: SupervisorName,
    /// The command the proposal offers.
    pub command: Command,
    /// The supervisor's reason for the command, limited to 16 KiB of UTF-8 text.
    pub reason: RoomText,
    /// Time the daemon accepted the proposal.
    pub at: Timestamp,
    /// The votes on the proposal, oldest first.
    pub votes: Vec<Vote>,
}
/// How the supervisors settled a proposal, without the human's vote.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Settlement {
    /// The votes agreed and the proposal ran as its proposer asked.
    Agreed,
    /// The proposal was discarded: its proposer or the lead left the configuration, or its permission or target is gone.
    Dropped,
}
/// The settlement of one proposal, kept beside the proposals so that a proposal's own record stays unchanged.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProposalSettlement {
    /// The settled proposal.
    pub id: ProposalId,
    /// How it was settled.
    pub settlement: Settlement,
}
impl State {
    /// The settlement recorded for proposal `id` by the supervisors, if there is one.
    #[must_use]
    pub fn proposal_settlement(&self, id: &ProposalId) -> Option<Settlement> {
        self.supervision
            .as_ref()
            .and_then(|room| room.settlements.iter().find(|settled| &settled.id == id))
            .map(|settled| settled.settlement)
    }
    /// Settlements recorded by the supervisors, in the order they were made; empty before the first one.
    #[must_use]
    pub fn proposal_settlements(&self) -> &[ProposalSettlement] {
        match &self.supervision {
            Some(room) => &room.settlements,
            None => &[],
        }
    }
    /// Replaces the recorded settlements; an empty list is omitted from the saved state.
    pub fn set_proposal_settlements(&mut self, settlements: Vec<ProposalSettlement>) {
        if settlements.is_empty() {
            if let Some(room) = &mut self.supervision {
                room.settlements.clear();
            }
        } else {
            self.supervision.get_or_insert_default().settlements = settlements;
        }
    }
    /// Proposals whose unresolved outcome the human has been told about, in the order they were told.
    #[must_use]
    pub fn proposal_escalations(&self) -> &[ProposalId] {
        match &self.supervision {
            Some(room) => &room.escalations,
            None => &[],
        }
    }

    /// Replaces the proposals the human has been told about; an empty list is omitted from the saved state.
    pub fn set_proposal_escalations(&mut self, ids: Vec<ProposalId>) {
        if ids.is_empty() {
            if let Some(room) = &mut self.supervision {
                room.escalations.clear();
            }
        } else {
            self.supervision.get_or_insert_default().escalations = ids;
        }
    }

    /// Proposals retained in state, oldest first; empty in state written before proposals.
    #[must_use]
    pub fn proposals(&self) -> &[Proposal] {
        match &self.supervision {
            Some(room) => &room.proposals,
            None => &[],
        }
    }
    /// Replaces the retained proposals.
    pub fn set_proposals(&mut self, proposals: Vec<Proposal>) {
        if proposals.is_empty() {
            if let Some(room) = &mut self.supervision {
                room.proposals.clear();
            }
        } else {
            self.supervision.get_or_insert_default().proposals = proposals;
        }
    }
}
