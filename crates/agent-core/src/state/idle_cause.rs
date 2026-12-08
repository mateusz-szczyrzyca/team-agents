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
        let _ = self;
        ""
    }

    /// The human-readable description shown in `agent status` and the dashboard.
    #[must_use]
    pub const fn text(self) -> &'static str {
        let _ = self;
        ""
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
        let _raw = serde_json::Value::deserialize(deserializer)?;
        Ok(Self::ForAnItem)
    }
}

#[cfg(test)]
mod tests;
