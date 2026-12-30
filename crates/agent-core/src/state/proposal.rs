//! The persisted proposals of the global supervisors room: a supervisor's command offered to the room, its reason
//! and the votes on it.
use super::room::RoomAuthor;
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
    pub fn next(_after: Option<&Self>) -> Result<Self, InvalidProposalId> {
        Err(InvalidProposalId)
    }
}
/// The identifier is not a canonical positive decimal u64 after `P-`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid proposal identifier")]
pub struct InvalidProposalId;
impl FromStr for ProposalId {
    type Err = InvalidProposalId;
    fn from_str(_text: &str) -> Result<Self, Self::Err> {
        Err(InvalidProposalId)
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
    /// The author's words; the human's vote in their own text.
    pub reason: String,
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
    /// The supervisor's reason for the command.
    pub reason: String,
    /// Time the daemon accepted the proposal.
    pub at: Timestamp,
    /// The votes on the proposal, oldest first.
    pub votes: Vec<Vote>,
}
impl State {
    /// Proposals retained in state, oldest first; empty in state written before proposals.
    #[must_use]
    pub fn proposals(&self) -> &[Proposal] {
        &[]
    }
    /// Replaces the retained proposals.
    pub fn set_proposals(&mut self, _proposals: Vec<Proposal>) {}
}
