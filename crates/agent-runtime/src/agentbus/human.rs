//! The messages the bus holds for the human: what the daemon turns into notifications for the human.
//!
//! The log is read the way [`super::latest`] reads it: without a lock, changing nothing. The caller keeps the cursor,
//! the byte after the last complete line it has read, and passes it back at the next look.

use std::io::{Read, Seek};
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
    /// For each of the `messages`, the byte after its line: the cursor that keeps it and the ones before it as read.
    pub ends: Vec<u64>,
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
pub fn messages_to_human(bus_dir: &Path, cursor: u64) -> Result<HumanMessages, HumanMessagesError> {
    let path = bus_dir.join(LOG_FILE);
    let read = |source| HumanMessagesError::Read {
        path: path.clone(),
        source,
    };
    let mut file = match std::fs::File::open(&path) {
        Ok(file) => file,
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => {
            return Ok(HumanMessages {
                messages: Vec::new(),
                ends: Vec::new(),
                cursor,
            });
        }
        Err(source) => return Err(read(source)),
    };
    let len = file.metadata().map_err(read)?.len();
    if cursor > len {
        // The log was cut or replaced after the last look: the messages it holds now were not read before, and the
        // cursor follows the log from its end, so that the next look reads what is written after this one.
        tracing::warn!(
            path = ?path,
            cursor,
            len,
            "the bus log is shorter than the cursor of the messages for the human"
        );
        return Ok(HumanMessages {
            messages: Vec::new(),
            ends: Vec::new(),
            cursor: len,
        });
    }
    file.seek(std::io::SeekFrom::Start(cursor)).map_err(read)?;
    let mut bytes = Vec::new();
    file.take(len.saturating_sub(cursor))
        .read_to_end(&mut bytes)
        .map_err(read)?;
    let mut messages = Vec::new();
    let mut ends = Vec::new();
    let mut consumed: u64 = 0;
    // A piece without its line break is the last line, being written: it is not read, and the cursor stays before it.
    for piece in bytes.split_inclusive(|byte| *byte == b'\n') {
        let Some(body) = piece.strip_suffix(b"\n") else {
            break;
        };
        let line_at = cursor.saturating_add(consumed);
        consumed = consumed.saturating_add(piece_len(piece));
        if body.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        match serde_json::from_slice::<Line>(body) {
            Ok(line) if line.to == HUMAN => {
                messages.push(HumanMessage {
                    from: line.from,
                    team: line.team,
                    text: line.text,
                    at: line.ts,
                });
                ends.push(cursor.saturating_add(consumed));
            }
            Ok(_) => {}
            Err(source) => tracing::warn!(
                path = ?path,
                offset = line_at,
                error = %source,
                "a line of the bus log is not a message: it is skipped"
            ),
        }
    }
    Ok(HumanMessages {
        messages,
        ends,
        cursor: cursor.saturating_add(consumed),
    })
}

/// The length of the log of the bus in `bus_dir`: the cursor that skips every message written so far. A log that does
/// not exist yet has length 0.
///
/// # Errors
/// [`HumanMessagesError::Read`] when the log cannot be measured.
pub fn log_end(bus_dir: &Path) -> Result<u64, HumanMessagesError> {
    let path = bus_dir.join(LOG_FILE);
    match std::fs::metadata(&path) {
        Ok(meta) => Ok(meta.len()),
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => Ok(0),
        Err(source) => Err(HumanMessagesError::Read { path, source }),
    }
}

/// The recipient the bus writes for the human.
const HUMAN: &str = "human";

/// A line of the log, as far as the messages for the human need it: the rest of the message is not read.
#[derive(serde::Deserialize)]
struct Line {
    /// The sender.
    from: String,
    /// The recipient.
    to: String,
    /// The team the message is bound to; absent in the messages that are not bound to one.
    #[serde(default)]
    team: String,
    /// The text of the message.
    text: String,
    /// The local time the bus recorded.
    #[serde(default)]
    ts: String,
}

/// The length of a piece of the log as a cursor counts it. A length in memory is never above `u64::MAX` on the
/// targets the daemon runs on, so the saturation only keeps the arithmetic total.
fn piece_len(piece: &[u8]) -> u64 {
    u64::try_from(piece.len()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests;
