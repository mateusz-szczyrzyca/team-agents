//! Why a member's task is stopped or waiting.

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::StopCause;

/// Why a member's task is currently [`crate::status::TaskStatus::Stopped`] or
/// [`crate::status::TaskStatus::Waiting`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdleCause {
    /// Stopped by the human or the harness with a [`StopCause`].
    Stopped(StopCause),
    /// A reviewer had no review work left to do.
    NoReview,
    /// The member's work was handed over to the lead.
    WorkToLead,
    /// The member hung and the lead took over.
    HungToLead,
    /// The member's run ended with `STATUS: SLEEPING`.
    Sleeping,
    /// A solo task waits while its item is already in flight.
    ItemInFlight,
    /// A reviewer waits between reviews.
    NextReview,
    /// A member waits to be assigned an item.
    ForAnItem,
}

impl IdleCause {
    /// The stable `snake_case` name stored in `state.json` and daemon logs.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Stopped(cause) => cause.as_str(),
            Self::NoReview => "no_review",
            Self::WorkToLead => "work_to_lead",
            Self::HungToLead => "hung_to_lead",
            Self::Sleeping => "sleeping",
            Self::ItemInFlight => "item_in_flight",
            Self::NextReview => "next_review",
            Self::ForAnItem => "for_an_item",
        }
    }

    /// The human-readable description shown in `agent status` and the dashboard.
    #[must_use]
    pub const fn text(self) -> &'static str {
        match self {
            Self::Stopped(StopCause::Human) => "by the human",
            Self::Stopped(StopCause::OutsideRound) => "by the harness: outside an open round",
            Self::Stopped(StopCause::RoundOverdue) => "by the harness: round overdue",
            Self::Stopped(StopCause::CommitCut) => "by the harness: cut, did not commit",
            Self::Stopped(StopCause::LeadShift) => "by the harness: lead shift",
            Self::Stopped(StopCause::Swap) => "by the harness: swapped",
            Self::Stopped(StopCause::SilentOpinion) => "by the harness: replaced, silent opinion",
            Self::Stopped(StopCause::Investigation) => "by the harness: investigation ended",
            Self::Stopped(StopCause::WorkerSeconds) => "by the harness: worker run past its seconds",
            Self::NoReview => "no review to do",
            Self::WorkToLead => "its work went to the lead",
            Self::HungToLead => "it hung, the lead takes over",
            Self::Sleeping => "its run slept: for messages or a worker",
            Self::ItemInFlight => "its item is in flight",
            Self::NextReview => "for the next review",
            Self::ForAnItem => "for an item",
        }
    }

    /// Parses a `snake_case` name into an [`IdleCause`], returning `None` for any unknown value.
    #[must_use]
    fn from_name(raw: &str) -> Option<Self> {
        match raw {
            "human" => Some(Self::Stopped(StopCause::Human)),
            "commit_cut" => Some(Self::Stopped(StopCause::CommitCut)),
            "round_overdue" => Some(Self::Stopped(StopCause::RoundOverdue)),
            "lead_shift" => Some(Self::Stopped(StopCause::LeadShift)),
            "swap" => Some(Self::Stopped(StopCause::Swap)),
            "outside_round" => Some(Self::Stopped(StopCause::OutsideRound)),
            "silent_opinion" => Some(Self::Stopped(StopCause::SilentOpinion)),
            "investigation" => Some(Self::Stopped(StopCause::Investigation)),
            "worker_seconds" => Some(Self::Stopped(StopCause::WorkerSeconds)),
            "no_review" => Some(Self::NoReview),
            "work_to_lead" => Some(Self::WorkToLead),
            "hung_to_lead" => Some(Self::HungToLead),
            "sleeping" => Some(Self::Sleeping),
            "item_in_flight" => Some(Self::ItemInFlight),
            "next_review" => Some(Self::NextReview),
            "for_an_item" => Some(Self::ForAnItem),
            _ => None,
        }
    }
}

impl std::fmt::Display for IdleCause {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl Serialize for IdleCause {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for IdleCause {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::from_name(&raw).ok_or_else(|| serde::de::Error::custom(format!("unknown idle cause {raw:?}")))
    }
}

#[cfg(test)]
mod tests;
