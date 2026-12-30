//! Pure agreement rules for supervisor proposals: whether a proposal runs, waits, needs the human or is dropped.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use time::Duration;

use crate::config::SupervisorName;
use crate::state::Timestamp;

#[cfg(test)]
mod tests;

/// Seconds in one hour, for turning `lead_hours` into a duration.
const SECONDS_PER_HOUR: i64 = 3600;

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

/// Whether the objection time of a proposal has passed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Deadline {
    /// The objection time is still open.
    Open,
    /// The objection time has passed.
    Due,
}

/// Decides what becomes of a proposal under `rule`.
///
/// A proposal whose proposer or lead is not in `supervisors` is dropped. The human's vote decides at once whatever
/// the rule. With fewer than two supervisors the request runs at once, as with one supervisor nothing changes.
#[must_use]
pub fn decide(rule: Agreement, input: &Input<'_>) -> Outcome {
    let supervisors = input.supervisors;
    if !supervisors.contains(input.proposer) || !supervisors.contains(input.lead) {
        return Outcome::Drop;
    }
    let mut ballots: BTreeMap<&SupervisorName, Vote> = BTreeMap::new();
    let mut human = None;
    for ballot in input.votes {
        match &ballot.voter {
            Voter::Human => human = Some(ballot.vote),
            Voter::Supervisor(name) => {
                if supervisors.contains(name) && name != input.proposer {
                    ballots.insert(name, ballot.vote);
                }
            }
        }
    }
    if let Some(vote) = human {
        return match vote {
            Vote::Yes => Outcome::Run,
            Vote::No => Outcome::Drop,
        };
    }
    if supervisors.len() < 2 {
        return Outcome::Run;
    }
    let elapsed = input.now.as_utc() - input.opened_at.as_utc();
    let objection = Duration::minutes(i64::from(input.objection_minutes));
    let deadline = if elapsed >= objection {
        Deadline::Due
    } else {
        Deadline::Open
    };
    match rule {
        Agreement::Lead => decide_lead(input, &ballots, deadline),
        Agreement::ConsensusOrHuman => decide_consensus(input, &ballots, deadline),
        Agreement::Majority => decide_majority(input, &ballots, deadline),
    }
}

/// The `lead` rule: the lead's own proposal runs at the deadline without a no; another runs on the lead's yes.
fn decide_lead(input: &Input<'_>, ballots: &BTreeMap<&SupervisorName, Vote>, deadline: Deadline) -> Outcome {
    if input.proposer == input.lead {
        if deadline == Deadline::Open {
            return Outcome::Wait;
        }
        let stopped = input
            .supervisors
            .iter()
            .filter(|name| *name != input.proposer)
            .any(|name| ballots.get(name) == Some(&Vote::No));
        return if stopped { Outcome::Unresolved } else { Outcome::Run };
    }
    if ballots.get(input.lead) == Some(&Vote::Yes) {
        return Outcome::Run;
    }
    match deadline {
        Deadline::Due => Outcome::Unresolved,
        Deadline::Open => Outcome::Wait,
    }
}

/// The `consensus_or_human` rule: runs once every other supervisor voted yes, otherwise waits for the deadline.
fn decide_consensus(input: &Input<'_>, ballots: &BTreeMap<&SupervisorName, Vote>, deadline: Deadline) -> Outcome {
    let all_yes = input
        .supervisors
        .iter()
        .filter(|name| *name != input.proposer)
        .all(|name| ballots.get(name) == Some(&Vote::Yes));
    if all_yes {
        return Outcome::Run;
    }
    match deadline {
        Deadline::Due => Outcome::Unresolved,
        Deadline::Open => Outcome::Wait,
    }
}

/// The `majority` rule: runs once more than half of all supervisors, the proposer included, voted yes.
fn decide_majority(input: &Input<'_>, ballots: &BTreeMap<&SupervisorName, Vote>, deadline: Deadline) -> Outcome {
    let mut yes = 1_usize;
    for name in input.supervisors.iter().filter(|name| *name != input.proposer) {
        if ballots.get(name) == Some(&Vote::Yes) {
            yes = yes.saturating_add(1);
        }
    }
    if yes > input.supervisors.len() / 2 {
        return Outcome::Run;
    }
    match deadline {
        Deadline::Due => Outcome::Unresolved,
        Deadline::Open => Outcome::Wait,
    }
}

/// The supervisor leading the table order at `now`, passing to the next supervisor every `lead_hours`.
///
/// The first supervisor leads from `since` until `lead_hours` have passed; a clock before `since` keeps the first.
/// Zero `lead_hours` keeps the first supervisor. Returns `None` for an empty order or when the elapsed rotation
/// count does not fit a `usize`.
#[must_use]
pub fn current_lead(
    order: &[SupervisorName],
    lead_hours: u16,
    since: Timestamp,
    now: Timestamp,
) -> Option<&SupervisorName> {
    let count = order.len();
    if count == 0 {
        return None;
    }
    let elapsed = (now.as_utc() - since.as_utc()).whole_seconds().max(0);
    let period = i64::from(lead_hours).saturating_mul(SECONDS_PER_HOUR);
    let steps = if period > 0 { elapsed / period } else { 0 };
    let steps = usize::try_from(steps).ok()?;
    order.get(steps % count)
}
