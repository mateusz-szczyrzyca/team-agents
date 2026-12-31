//! Answers `Command::HistoryView` from the history file on the connection's task, outside the owner loop.
//!
//! The daemon renders the view with the printers the CLI uses for the file, so a supervisor without a local
//! `history.db` reads byte for byte what the file would give. The work runs on the shared bounded pool of history
//! reads, and the text must fit the answer budget.

use std::path::Path;

use agent_core::local_time::Zone;
use agent_core::protocol::{Failure, FailureKind, HistoryView, HistoryViewRequest, Reply, ViewFormat, ViewZone};
use agent_core::story::StoryOptions;
use agent_runtime::process::error_chain;
use time::UtcOffset;

use super::history_query::{CONTINUATION_BYTES, HistoryWork, MAX_HISTORY_ANSWER_BYTES};
use crate::commands::log::{Format, LogError, LogRequest, log_in};
use crate::environment::unknown_offset_at;

/// The result of a history view, refused with a [`Failure`] the client can act on.
type Res<T = ()> = Result<T, Failure>;

/// Answers one `agent log` view read-only from `path`, rendered by the daemon.
pub(super) async fn answer(work: &HistoryWork, path: Option<&Path>, request: HistoryViewRequest) -> Res<Reply> {
    let path = path
        .ok_or_else(|| failure(FailureKind::Internal, "no history"))?
        .to_path_buf();
    let zone = zone_of(request.zone)?;
    let log_request = log_request_of(request.view)?;
    let text = work
        .run(move |cancel| {
            cancel.check()?;
            let mut out = Vec::new();
            log_in(&path, &log_request, zone, &mut out).map_err(|error| view_failure(&error))?;
            cancel.check()?;
            Ok(out)
        })
        .await?;
    Ok(Reply::HistoryText {
        text: fit(text, MAX_HISTORY_ANSWER_BYTES - CONTINUATION_BYTES)?,
    })
}

/// The `agent log` request of a view: its scope and how it prints.
fn log_request_of(view: HistoryView) -> Res<LogRequest> {
    let HistoryView::Story { round, team, format } = view;
    let selection = match (round, team) {
        (Some(round), None) => agent_core::story::Selection::Round(round),
        (None, Some(team)) => agent_core::story::Selection::Team(team),
        (None, None) => {
            return Err(failure(
                FailureKind::Invalid,
                "name a round (--round round-...) or a team (--team team-...)",
            ));
        }
        (Some(_), Some(_)) => return Err(failure(FailureKind::Invalid, "name a round or a team, not both")),
    };
    let format = match format {
        ViewFormat::Text { prompts, steps } => Format::Text(StoryOptions { prompts, steps }),
        ViewFormat::Json => Format::Json,
    };
    Ok(LogRequest { selection, format })
}

/// The text of `text` when it fits `max` bytes, or a refusal naming narrower forms.
fn fit(text: Vec<u8>, max: usize) -> Res<String> {
    if text.len() > max {
        return Err(failure(
            FailureKind::Invalid,
            "the view is larger than 4 MiB; narrow it: a --round instead of a --team, --no-steps, or the rows \
             (agent log --team T -n 50)",
        ));
    }
    String::from_utf8(text).map_err(|error| failure(FailureKind::Internal, format!("the view is not text: {error}")))
}

/// The zone in which `view` writes its times.
fn zone_of(view: ViewZone) -> Res<Zone> {
    match view {
        ViewZone::Utc => Ok(Zone::Utc),
        ViewZone::Offset { seconds } => UtcOffset::from_whole_seconds(seconds)
            .map(Zone::Fixed)
            .map_err(|error| {
                failure(
                    FailureKind::Invalid,
                    format!("the offset {seconds} is outside the range of a zone: {error}"),
                )
            }),
        ViewZone::Unknown => Ok(Zone::Lookup(unknown_offset_at)),
    }
}

/// The failure of a view the daemon could not render, its kind the one the client acts on.
fn view_failure(error: &LogError) -> Failure {
    let kind = match error {
        LogError::UnknownRound { .. } | LogError::UnknownTeam { .. } | LogError::UnknownTask { .. } => {
            FailureKind::NotFound
        }
        LogError::NoSubject | LogError::TwoSubjects | LogError::Time { .. } | LogError::RemindersAlone => {
            FailureKind::Invalid
        }
        _ => FailureKind::Internal,
    };
    failure(kind, error_chain(error))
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
