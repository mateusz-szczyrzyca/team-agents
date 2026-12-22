//! The human's answer to the acceptance question of a failed `before_task_closes` check: run the failed checks again,
//! accept the team as done, or the reserved comment form of a later item.

/// What the human's answer to the acceptance question asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AcceptanceAnswer {
    /// `a`: run the failed checks again.
    RunAgain,
    /// `b`: accept the team as done.
    Accept,
    /// `c <text>`: a reserved comment, parsed but not acted on before item 4.2 merges.
    Comment(String),
}

/// Reads the human's answer to the acceptance question: `a` runs the failed checks again, `b` accepts the team as
/// done, and `c <text>` names the reserved comment. Any other answer, including a bare `c`, is not accepted.
#[must_use]
pub fn acceptance_answer(_text: &str) -> Option<AcceptanceAnswer> {
    None
}

#[cfg(test)]
mod tests;
