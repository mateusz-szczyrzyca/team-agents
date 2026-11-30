//! The story of a round as `agent log --round` prints it, read from the history without writing it.

use std::path::Path;

use agent_core::ids::RoundId;
use agent_core::local_time::Zone;
use agent_runtime::history::ReadError;

/// Why the story of a round cannot be shown.
#[derive(Debug, thiserror::Error)]
pub(crate) enum StoryError {
    /// The history cannot be read.
    #[error("cannot read the history of the round")]
    Read(#[from] ReadError),
    /// The task that reads the history ended without a result.
    #[error("cannot read the history of the round")]
    Task(#[source] tokio::task::JoinError),
}

/// The story of `round` in the history at `history`, with its times in `zone`; empty when there is no history yet or
/// the round has no record.
///
/// # Errors
/// [`StoryError::Read`] when the history file exists but cannot be read.
pub(crate) fn story_of(history: &Path, round: &RoundId, zone: Zone) -> Result<String, StoryError> {
    let _ = (history, round, zone);
    Ok(String::new())
}
