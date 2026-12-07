//! What a step says, as one piece of text: the part of a line of `agent log` after its time, which the story of a round
//! and `agent debug` show too.

#[cfg(test)]
mod tests;

use crate::cli::ActivityEvent;

/// How much of a step the text shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Detail {
    /// What the log shows by default: a message of the agent as its first line, a step as one line that is cut only
    /// above [`LINE_LIMIT`].
    Brief,
    /// `--full`: nothing is cut or left out.
    Full,
}

/// The longest a step's text is before it is cut, in characters.
pub const LINE_LIMIT: usize = 2000;

/// The text of `event`.
#[must_use]
pub fn event_text(event: &ActivityEvent, detail: Detail) -> String {
    let _ = (event, detail);
    String::new()
}
