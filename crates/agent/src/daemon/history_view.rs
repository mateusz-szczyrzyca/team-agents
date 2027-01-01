//! Answers `Command::HistoryView` from the history file on the connection's task, outside the owner loop.
//!
//! The daemon renders the view with the printers the CLI uses for the file, so a supervisor without a local
//! `history.db` reads byte for byte what the file would give. The work runs on the shared bounded pool of history
//! reads, and the text must fit the answer budget.

use std::io::{self, Write};
use std::path::Path;

use agent_core::local_time::Zone;
use agent_core::log::LogView;
use agent_core::protocol::{Failure, FailureKind, HistoryView, HistoryViewRequest, Reply, ViewZone};
use agent_core::state::Timestamp;
use agent_runtime::clock::SystemClock;
use agent_runtime::history::{CallQuery, CallWindow, Reader};
use agent_runtime::process::error_chain;
use time::UtcOffset;

use super::history_query::{CONTINUATION_BYTES, Cancel, HistoryWork, MAX_HISTORY_ANSWER_BYTES};
use crate::commands::log::calls;
use crate::commands::log::rows::CallFormat;
use crate::commands::log::views::{self, RunSelection};
use crate::commands::log::{LogError, LogRequest, log_from_reader_within, models, print_format, reminders};
use crate::environment::unknown_offset_at;

/// The result of a history view, refused with a [`Failure`] the client can act on.
type Res<T = ()> = Result<T, Failure>;

/// The bytes a `Response` frame adds around an encoded `HistoryText` reply, with the largest request id.
const HISTORY_TEXT_FRAME_OVERHEAD: usize = 128;

/// Why counting an encoded view stopped.
enum EncodedStop {
    /// The encoded reply would pass its budget.
    TooLarge,
    /// The history read was cancelled.
    Cancelled,
}

/// Counts the bytes of a JSON value up to a limit without keeping the text.
struct EncodedCounter<'a> {
    /// The bytes counted so far.
    written: usize,
    /// The most bytes the value may take.
    max: usize,
    /// Whether the history read was cancelled.
    cancelled: &'a dyn Fn() -> bool,
    /// Why counting stopped, if it did.
    stopped: Option<EncodedStop>,
}

impl io::Write for EncodedCounter<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.stopped.is_none() && (self.cancelled)() {
            self.stopped = Some(EncodedStop::Cancelled);
        }
        if self.stopped.is_none() && self.written.saturating_add(bytes.len()) > self.max {
            self.stopped = Some(EncodedStop::TooLarge);
        }
        if self.stopped.is_some() {
            return Err(io::Error::other("the encoded view stopped"));
        }
        self.written = self.written.saturating_add(bytes.len());
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Answers one `agent log` view read-only from `path`, rendered by the daemon.
pub(super) async fn answer(work: &HistoryWork, path: Option<&Path>, request: HistoryViewRequest) -> Res<Reply> {
    answer_within(work, path, request, MAX_HISTORY_ANSWER_BYTES - CONTINUATION_BYTES).await
}

/// Answers one `agent log` view within `max_bytes`, as [`answer`] does with the shared answer budget.
async fn answer_within(
    work: &HistoryWork,
    path: Option<&Path>,
    request: HistoryViewRequest,
    max_bytes: usize,
) -> Res<Reply> {
    let path = path
        .ok_or_else(|| failure(FailureKind::Internal, "no history"))?
        .to_path_buf();
    let zone = zone_of(request.zone)?;
    if matches!(
        request.view,
        HistoryView::Show {
            subject: LogView::Log,
            ..
        }
    ) {
        return Err(failure(FailureKind::Invalid, "--show log is a row query"));
    }
    let view = request.view;
    let show = matches!(view, HistoryView::Show { .. });
    let reply = work
        .run(move |cancel| {
            cancel.check()?;
            let reader = Reader::open(&path).map_err(|error| view_failure(&LogError::Read(error)))?;
            cancel.attach(reader.interrupt_handle());
            cancel.check()?;
            let (text, cursor) = match view {
                HistoryView::Story { round, team, format } => {
                    let log_request =
                        LogRequest::new(round, team, print_format(format)).map_err(|error| view_failure(&error))?;
                    let text = log_from_reader_within(&reader, &log_request, zone, max_bytes, cancel.probe())
                        .map_err(|error| view_failure(&error))?
                        .into_bytes();
                    (text, None)
                }
                HistoryView::Show {
                    subject,
                    round,
                    team,
                    task,
                    run,
                    agent,
                    format,
                } => {
                    let selection = RunSelection {
                        task: task.as_ref(),
                        run: run.as_ref(),
                        agent: agent.as_ref(),
                    };
                    let cancelled = cancel.probe();
                    let text = views::print_bounded(
                        &reader,
                        round,
                        team.as_ref(),
                        selection,
                        subject,
                        print_format(format),
                        zone,
                        max_bytes,
                        &cancelled,
                    )
                    .map_err(|error| view_failure(&error))?
                    .into_bytes();
                    (text, None)
                }
                HistoryView::Stats => (render_stats(&reader)?, None),
                HistoryView::Calls {
                    task,
                    run,
                    since,
                    until,
                    limit,
                    json,
                    after,
                } => {
                    let query = CallQuery {
                        task,
                        run,
                        since,
                        until,
                        window: CallWindow::Newest(limit),
                    };
                    let (text, cursor) = render_calls(&reader, &query, json, after, zone)?;
                    (text, Some(cursor))
                }
                HistoryView::Models { days, json } => (render_models(&path, days, json, zone)?, None),
                HistoryView::Reminders { days } => (render_reminders(&path, days)?, None),
            };
            cancel.check()?;
            finish_reply(text, cursor, show, max_bytes, cancel)
        })
        .await?;
    Ok(reply)
}

/// Fits the rendered text and cursor into a `HistoryText` reply within the answer budget.
fn finish_reply(text: Vec<u8>, cursor: Option<i64>, show: bool, max_bytes: usize, cancel: &Cancel) -> Res<Reply> {
    let refusal: fn() -> Failure = if show { show_too_large } else { too_large };
    let text = if show {
        fit_with(text, max_bytes, refusal)?
    } else {
        fit(text, max_bytes)?
    };
    let reply = Reply::HistoryText { text, cursor };
    let cancelled = cancel.probe();
    fit_encoded(
        &reply,
        MAX_HISTORY_ANSWER_BYTES - CONTINUATION_BYTES,
        &cancelled,
        refusal,
    )?;
    cancel.check()?;
    Ok(reply)
}

/// Renders the database statistics of `reader`.
fn render_stats(reader: &Reader) -> Res<Vec<u8>> {
    let statistics = reader
        .statistics()
        .map_err(|error| view_failure(&LogError::Read(error)))?;
    let mut text = Vec::new();
    writeln!(text, "{statistics}").map_err(|error| failure(FailureKind::Internal, error.to_string()))?;
    Ok(text)
}

/// Renders the calls of `query` and returns the text and follow cursor.
fn render_calls(reader: &Reader, query: &CallQuery, json: bool, after: Option<i64>, zone: Zone) -> Res<(Vec<u8>, i64)> {
    let format = if json { CallFormat::Json } else { CallFormat::Lines };
    let mut text = Vec::new();
    let cursor = match after {
        None => {
            let rows = reader
                .outside_calls(query)
                .map_err(|error| view_failure(&LogError::Read(error)))?;
            for row in &rows {
                calls::write_row(row, format, zone, &mut text).map_err(|error| view_failure(&error))?;
            }
            match rows.last() {
                Some(row) => row.id,
                None => calls::newest_id(reader).map_err(|error| view_failure(&error))?,
            }
        }
        Some(mut cursor) => {
            let rows = calls::next_page(reader, query, &mut cursor, calls::FOLLOW_PAGE)
                .map_err(|error| view_failure(&error))?;
            for row in &rows {
                calls::write_row(row, format, zone, &mut text).map_err(|error| view_failure(&error))?;
            }
            cursor
        }
    };
    Ok((text, cursor))
}

/// Renders the model profiles of `path` with the daemon clock and `zone`.
fn render_models(path: &Path, days: u32, json: bool, zone: Zone) -> Res<Vec<u8>> {
    let now = Timestamp::now(&SystemClock).map_err(|error| view_failure(&LogError::from(error)))?;
    let format = if json { CallFormat::Json } else { CallFormat::Lines };
    let mut text = Vec::new();
    models::print(path, days, now, zone, format, &mut text).map_err(|error| view_failure(&error))?;
    Ok(text)
}

/// Renders the reminders of `path` with the daemon clock.
fn render_reminders(path: &Path, days: u32) -> Res<Vec<u8>> {
    let now = Timestamp::now(&SystemClock).map_err(|error| view_failure(&LogError::from(error)))?;
    let mut text = Vec::new();
    reminders::print_reminders(path, days, now, &mut text).map_err(|error| view_failure(&error))?;
    Ok(text)
}

/// Checks that the encoded `HistoryText` reply and its response frame fit `max` bytes.
fn fit_encoded(reply: &Reply, max: usize, cancelled: &dyn Fn() -> bool, refusal: fn() -> Failure) -> Res {
    let mut counter = EncodedCounter {
        written: 0,
        max: max.saturating_sub(HISTORY_TEXT_FRAME_OVERHEAD),
        cancelled,
        stopped: None,
    };
    let result = serde_json::to_writer(&mut counter, reply);
    if let Some(stop) = counter.stopped {
        return Err(match stop {
            EncodedStop::TooLarge => refusal(),
            EncodedStop::Cancelled => failure(FailureKind::Refused, "history read cancelled"),
        });
    }
    result.map_err(|error| failure(FailureKind::Internal, error.to_string()))?;
    Ok(())
}

/// The text of `text` when it fits `max` bytes, or a refusal naming narrower forms.
fn fit(text: Vec<u8>, max: usize) -> Res<String> {
    fit_with(text, max, too_large)
}

/// The text of `text` when it fits `max` bytes, or `refusal` when it does not.
fn fit_with(text: Vec<u8>, max: usize, refusal: fn() -> Failure) -> Res<String> {
    if text.len() > max {
        return Err(refusal());
    }
    String::from_utf8(text).map_err(|error| failure(FailureKind::Internal, format!("the view is not text: {error}")))
}

/// The refusal of a view larger than the answer budget, naming narrower forms.
fn too_large() -> Failure {
    failure(
        FailureKind::Invalid,
        "the view is larger than 4 MiB; narrow it: a --round instead of a --team, --no-steps, or the rows \
         (agent log --team T -n 50)",
    )
}

/// The refusal of a `--show` view larger than the answer budget, naming the forms that narrow it.
fn show_too_large() -> Failure {
    failure(
        FailureKind::Invalid,
        "the view is larger than 4 MiB; narrow it: a --round or --task instead of a --team, or the rows \
         (agent log --team T -n 50)",
    )
}

/// The zone in which `view` writes its times.
fn zone_of(view: ViewZone) -> Res<Zone> {
    match view {
        ViewZone::Utc => Ok(Zone::Utc),
        ViewZone::Offset { seconds } => UtcOffset::from_whole_seconds(seconds)
            .map(Zone::Fixed)
            .map_err(|_error| failure(FailureKind::Invalid, format!("zone offset {seconds} s is out of range"))),
        ViewZone::Unknown => Ok(Zone::Lookup(unknown_offset_at)),
    }
}

/// The failure of a view the daemon could not render, its kind the one the client acts on.
fn view_failure(error: &LogError) -> Failure {
    let kind = match error {
        LogError::UnknownRound { .. } | LogError::UnknownTeam { .. } | LogError::UnknownTask { .. } => {
            FailureKind::NotFound
        }
        LogError::NoSubject
        | LogError::TwoSubjects
        | LogError::Time { .. }
        | LogError::RemindersAlone
        | LogError::ModelsRange
        | LogError::TooLarge
        | LogError::ShowTooLarge
        | LogError::RecordsTooLarge => FailureKind::Invalid,
        LogError::Cancelled => FailureKind::Refused,
        LogError::FollowRuntime(_)
        | LogError::Read(_)
        | LogError::Daemon(_)
        | LogError::InvalidHistory(_)
        | LogError::UnexpectedReply(_)
        | LogError::HistoryCut(_)
        | LogError::Output(_)
        | LogError::Clock(_)
        | LogError::ModelsLocalTime(_) => FailureKind::Internal,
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
