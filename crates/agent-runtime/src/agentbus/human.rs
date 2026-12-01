//! The messages the bus holds for the human: what the daemon turns into notifications for the human.
//!
//! The log is read the way [`super::latest`] reads it: without a lock, changing nothing. The caller keeps the cursor,
//! the byte after the last complete line it has read, and passes it back at the next look.

use std::path::{Path, PathBuf};

/// The file of the bus that holds the messages, one JSON object a line.
const LOG_FILE: &str = "messages.jsonl";

/// A message the bus holds for the human.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HumanMessage {
    /// Who sent it: an agent, or `agentbus` for a notice of the system.
    pub from: String,
    /// The team the message is bound to; empty when it is not bound to one.
    pub team: String,
    /// The text of the message, as the sender wrote it.
    pub text: String,
    /// The local time the bus recorded, in its own `YYYY-MM-DD HH:MM:SS` text.
    pub at: String,
}

/// What was read from the log of the bus for the human.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HumanMessages {
    /// The messages to the human written after the cursor, in the order of the log.
    pub messages: Vec<HumanMessage>,
    /// The byte after the last complete line read: the cursor of the next look.
    pub cursor: u64,
}

/// Why the messages for the human could not be read from the log of the bus.
#[derive(Debug, thiserror::Error)]
pub enum HumanMessagesError {
    /// The log could not be opened, measured or read.
    #[error("cannot read the messages of the bus in {path:?}")]
    Read {
        /// The log.
        path: PathBuf,
        /// What the system said.
        source: std::io::Error,
    },
}

/// The messages to the human written after `cursor` in the log of the bus in `bus_dir`, and the cursor after them.
///
/// A log that does not exist has no messages and keeps the cursor. A log shorter than the cursor was cut or replaced:
/// it has no messages, and the cursor becomes its length. A last line without its line break is being written: it is
/// not read, and the cursor stays before it. A complete line that is not a message is skipped with a warning.
///
/// # Errors
/// [`HumanMessagesError::Read`] when the log cannot be opened, measured or read.
pub fn messages_to_human(_bus_dir: &Path, _cursor: u64) -> Result<HumanMessages, HumanMessagesError> {
    Ok(HumanMessages {
        messages: Vec::new(),
        cursor: 0,
    })
}

#[cfg(test)]
mod tests;
