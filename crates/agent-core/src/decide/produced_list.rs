//! The human's answer to a post-merge produced task list question: `a` starts it with the recommended agents,
//! `run: <agent> ...` starts it with those agents, and `b` leaves the list in the repository.

use crate::protocol::AgentList;

/// What the human's answer to a produced task list question asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProducedListAnswer {
    /// `a`: start the produced task list with the recommended agents.
    Recommended,
    /// `run: <agent> ...`: start the produced task list with these agents.
    Run(AgentList),
    /// `b`: do not start the produced task list.
    Dismiss,
}

/// Reads the human's answer to a produced task list question: `a`, `run: <agent> ...`, or `b`. Any other answer
/// returns `None`.
#[must_use]
pub fn produced_list_answer(_text: &str) -> Option<ProducedListAnswer> {
    None
}

#[cfg(test)]
mod tests;
