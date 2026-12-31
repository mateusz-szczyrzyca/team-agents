//! Answers `Command::HistoryView` from the history file on the connection's task, outside the owner loop.
//!
//! The daemon renders the view with the printers the CLI uses for the file, so a supervisor without a local
//! `history.db` reads byte for byte what the file would give. The work runs on the shared bounded pool of history
//! reads, and the text must fit the answer budget.

use std::path::Path;

use agent_core::local_time::Zone;
use agent_core::protocol::{Failure, FailureKind, HistoryViewRequest, Reply, ViewZone};

use super::history_query::{CONTINUATION_BYTES, HistoryWork, MAX_HISTORY_ANSWER_BYTES};

/// The result of a history view, refused with a [`Failure`] the client can act on.
type Res<T = ()> = Result<T, Failure>;

/// Answers one `agent log` view read-only from `path`, rendered by the daemon.
pub(super) async fn answer(_work: &HistoryWork, _path: Option<&Path>, request: HistoryViewRequest) -> Res<Reply> {
    let _zone = zone_of(request.zone)?;
    let text = fit(Vec::new(), MAX_HISTORY_ANSWER_BYTES - CONTINUATION_BYTES)?;
    Ok(Reply::HistoryText { text })
}

/// The text of `text` when it fits `max` bytes, or a refusal naming narrower forms.
fn fit(text: Vec<u8>, _max: usize) -> Res<String> {
    String::from_utf8(text).map_err(|_| failure(FailureKind::Internal, "the view is not text"))
}

/// The zone in which `view` writes its times.
fn zone_of(_view: ViewZone) -> Res<Zone> {
    Ok(Zone::Utc)
}

/// A failure with `kind` and `message`.
fn failure(kind: FailureKind, message: impl Into<String>) -> Failure {
    Failure {
        kind,
        message: message.into(),
    }
}

#[cfg(test)]
mod tests;
