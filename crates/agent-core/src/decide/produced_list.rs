//! The human's answer to a post-merge produced task list question: `a` starts it with the recommended agents,
//! `run: <agent> ...` starts it with those agents, and `b` leaves the list in the repository.

use crate::ids::AgentName;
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
pub fn produced_list_answer(text: &str) -> Option<ProducedListAnswer> {
    let text = text.trim();
    if let Some((prefix, rest)) = text.split_once(':')
        && prefix.trim().eq_ignore_ascii_case("run")
    {
        let names = rest
            .split_whitespace()
            .map(str::parse::<AgentName>)
            .collect::<Result<Vec<_>, _>>()
            .ok()?;
        let agents = AgentList::try_from(names).ok()?;
        return Some(ProducedListAnswer::Run(agents));
    }
    let mut chars = text.chars();
    let first = chars.next()?;
    let rest = chars.as_str();
    if rest.chars().next().is_some_and(char::is_alphanumeric) {
        return None;
    }
    match first.to_ascii_lowercase() {
        'a' => Some(ProducedListAnswer::Recommended),
        'b' => Some(ProducedListAnswer::Dismiss),
        _ => None,
    }
}

#[cfg(test)]
mod tests;
