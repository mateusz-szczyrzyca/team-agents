//! Pure agreement rules for supervisor proposals: whether a proposal runs, waits, needs the human or is dropped.

use serde::{Deserialize, Serialize};

use crate::config::SupervisorName;
use crate::state::Timestamp;

#[cfg(test)]
mod tests;

/// How supervisors agree on a proposal.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Agreement {
    /// The lead's proposal runs after the objection time unless someone votes no; another supervisor's proposal
    /// runs when the lead votes yes.
    #[default]
    Lead,
    /// A proposal runs when every other supervisor voted yes.
    ConsensusOrHuman,
    /// A proposal runs when more than half of all supervisors are for it.
    Majority,
}

/// One supervisor's or the human's vote on a proposal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Vote {
    /// For the proposal.
    Yes,
    /// Against the proposal.
    No,
}

/// Who cast a vote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Voter {
    /// A configured supervisor.
    Supervisor(SupervisorName),
    /// The human, whose vote decides at once whatever the rule.
    Human,
}

/// One vote and who cast it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ballot {
    /// Who voted.
    pub voter: Voter,
    /// The vote.
    pub vote: Vote,
}

/// Everything [`decide`] needs to judge one proposal.
#[derive(Debug, Clone, Copy)]
pub struct Input<'a> {
    /// The configured supervisors in table order.
    pub supervisors: &'a [SupervisorName],
    /// The supervisor who proposed; its proposal counts as its yes.
    pub proposer: &'a SupervisorName,
    /// The current lead supervisor.
    pub lead: &'a SupervisorName,
    /// Votes cast so far, in any order.
    pub votes: &'a [Ballot],
    /// When the proposal was opened.
    pub opened_at: Timestamp,
    /// How long the others have to vote, in minutes.
    pub objection_minutes: u16,
    /// The current time.
    pub now: Timestamp,
}

/// What is to become of a proposal now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// The proposal is agreed and runs.
    Run,
    /// More time or votes are needed.
    Wait,
    /// The deadline passed without agreement: the human must vote.
    Unresolved,
    /// The proposal is discarded: the human voted no, or it no longer belongs to a configured supervisor.
    Drop,
}

/// Decides what becomes of a proposal under `rule`.
#[must_use]
pub fn decide(_rule: Agreement, _input: &Input<'_>) -> Outcome {
    Outcome::Wait
}

/// The supervisor leading the table order at `now`, passing to the next supervisor every `lead_hours`.
#[must_use]
pub fn current_lead<'a>(
    order: &'a [SupervisorName],
    _lead_hours: u16,
    _since: Timestamp,
    _now: Timestamp,
) -> Option<&'a SupervisorName> {
    order.first()
}
