//! `agent log --calls`: the outside calls of the daemon (git, agentbus, GitHub) as one line each, read from the
//! history, which is opened directly: no daemon is asked.

use std::io::Write;
use std::path::Path;

use agent_core::ids::TaskId;
use agent_core::local_time::Zone;
use agent_runtime::history::{CallQuery, CallRow, CallWindow, Outcome, Reader};

use super::LogError;
use super::rows::{CallFormat, FOLLOW_PAUSE};

/// The longest text of the arguments in a line; a longer list is cut to this many characters.
const ARGS_CHARS: usize = 160;

/// Whether `agent log --calls` stops after the calls it prints, or follows the history.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Follow {
    /// Stop after the calls the history has now.
    Once,
    /// Keep printing the calls recorded after them.
    Keep,
}

/// The most calls one read of a round's calls takes; a longer list is read over several reads.
pub(super) const CALLS_PAGE: u32 = 500;

/// The most rows one follow read takes; a longer backlog is taken over several reads.
pub(crate) const FOLLOW_PAGE: u32 = 1000;

/// Prints the calls that `query` asks for in the history at `path`, oldest first: one line each, or with `format`
/// one JSON object each. With `follow`, the calls recorded after them follow, as they are written.
///
/// # Errors
/// [`LogError::Read`] when the history cannot be read, [`LogError::Output`] when `out` refuses the text,
/// [`LogError::FollowRuntime`] when a follow has no timer.
pub(super) fn print(
    path: &Path,
    query: &CallQuery,
    follow: Follow,
    format: CallFormat,
    zone: Zone,
    out: &mut impl Write,
) -> Result<(), LogError> {
    let reader = Reader::open(path)?;
    let rows = reader.outside_calls(query)?;
    for row in &rows {
        write_row(row, format, zone, out)?;
    }
    out.flush().map_err(LogError::Output)?;
    if follow == Follow::Once {
        return Ok(());
    }
    // The cursor is the id of the last call printed; with none printed, a follow starts after the newest call of the
    // history, so that no old call is printed.
    let mut cursor = match rows.last() {
        Some(row) => row.id,
        None => newest_id(&reader)?,
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(LogError::FollowRuntime)?;
    loop {
        // SQLite and stdout stay outside the async runtime. Only the cancellable timer runs inside it.
        runtime.block_on(async { tokio::time::sleep(FOLLOW_PAUSE).await });
        let page = next_page(&reader, query, &mut cursor, FOLLOW_PAGE)?;
        for row in &page {
            write_row(row, format, zone, out)?;
        }
        out.flush().map_err(LogError::Output)?;
    }
}

/// The rows of `query` after `cursor`, at most `page` of them, oldest first. The cursor moves to the id of the last
/// row returned, so the next call returns the rows after it.
///
/// # Errors
/// [`LogError::Read`] when the history cannot be read.
pub(crate) fn next_page(
    reader: &Reader,
    query: &CallQuery,
    cursor: &mut i64,
    page: u32,
) -> Result<Vec<CallRow>, LogError> {
    let rows = reader.outside_calls(&CallQuery {
        window: CallWindow::After {
            after: *cursor,
            limit: page,
        },
        ..query.clone()
    })?;
    if let Some(last) = rows.last() {
        *cursor = last.id;
    }
    Ok(rows)
}

/// The id of the newest row of the history, or zero when it has none.
///
/// # Errors
/// [`LogError::Read`] when the history cannot be read.
pub(crate) fn newest_id(reader: &Reader) -> Result<i64, LogError> {
    let newest = reader.outside_calls(&CallQuery {
        task: None,
        run: None,
        since: None,
        until: None,
        window: CallWindow::Newest(1),
    })?;
    // Ids start at one, so zero is a cursor that every later row is after.
    Ok(newest.first().map_or(0, |row| row.id))
}

/// Writes one call: its line, and for a call that did not succeed the first line of its stderr, indented.
///
/// # Errors
/// [`LogError::Output`] when `out` refuses the text.
pub(crate) fn write_row(row: &CallRow, format: CallFormat, zone: Zone, out: &mut impl Write) -> Result<(), LogError> {
    if format == CallFormat::Json {
        return writeln!(out, "{}", row.to_json()).map_err(LogError::Output);
    }
    writeln!(out, "{}", line_of(row, zone)).map_err(LogError::Output)?;
    if row.outcome != Outcome::Ok {
        // A failed call has a stderr line worth reading; an empty one is printed as an empty indented line.
        let first = row.stderr.lines().next().unwrap_or_default();
        writeln!(out, "    {first}").map_err(LogError::Output)?;
    }
    Ok(())
}

/// The call as one text line: time, tool, operation, task, code, outcome, duration and the arguments.
fn line_of(row: &CallRow, zone: Zone) -> String {
    let task = row.task.as_ref().map_or("-", TaskId::as_str);
    let code = row.code.map_or_else(|| "-".to_owned(), |code| code.to_string());
    let args: String = row.args.join(" ").chars().take(ARGS_CHARS).collect();
    format!(
        "{}  {}  {}  {}  {}  {}  {} ms  {}",
        zone.stamp(row.at),
        row.tool,
        row.operation,
        task,
        code,
        row.outcome,
        row.duration_ms,
        args
    )
}

#[cfg(test)]
mod tests;
