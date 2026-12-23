//! The human's answer to the acceptance question of a failed `before_task_closes` check: run the failed checks again,
//! accept the team as done, or the reserved comment form of a later item.

/// What the human's answer to the acceptance question asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AcceptanceAnswer {
    /// `a`: run the failed checks again.
    RunAgain,
    /// `b`: accept the team as done.
    Accept,
    /// `c <text>`: a comment; on an acceptance question that offers `c)`, starts a follow-up task with the text.
    Comment(String),
}

/// Reads the human's answer to the acceptance question: `a` runs the failed checks again, `b` accepts the team as
/// done, and `c <text>` names a comment for a follow-up task. Any other answer, including a bare `c`, is not accepted.
#[must_use]
pub fn acceptance_answer(text: &str) -> Option<AcceptanceAnswer> {
    let text = text.trim();
    let mut chars = text.chars();
    let first = chars.next()?;
    let rest = chars.as_str();
    if rest.chars().next().is_some_and(char::is_alphanumeric) {
        return None;
    }
    match first.to_ascii_lowercase() {
        'a' => Some(AcceptanceAnswer::RunAgain),
        'b' => Some(AcceptanceAnswer::Accept),
        'c' if rest.chars().next().is_some_and(char::is_whitespace) => {
            let comment = rest.trim();
            (!comment.is_empty()).then(|| AcceptanceAnswer::Comment(comment.to_owned()))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests;
