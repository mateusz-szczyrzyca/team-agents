//! Reads one `agent log` view through the daemon, for a supervisor without a local history.
//!
//! The daemon renders the view with the printers the file path uses and sends the text back; this writes it to `out`
//! unchanged, so the output through the daemon is byte for byte the output from the file.

use std::io::Write;
use std::path::Path;

use agent_core::protocol::{Client, Command, HistoryView, HistoryViewRequest, Reply, ViewZone};

use super::LogError;
use crate::client::Connection;
use crate::commands::status::kind_of;

/// Starts the current-thread runtime of a daemon view.
fn runtime() -> Result<tokio::runtime::Runtime, LogError> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(LogError::FollowRuntime)
}

/// Sends one history view on `connection`, writes its text to `out` and returns its cursor.
///
/// # Errors
/// [`LogError::Daemon`] when the request fails, [`LogError::UnexpectedReply`] when the daemon answers with another
/// reply, [`LogError::Output`] when `out` refuses the text.
fn request(
    runtime: &tokio::runtime::Runtime,
    connection: &mut Connection,
    view: HistoryView,
    zone: ViewZone,
    out: &mut impl Write,
) -> Result<Option<i64>, LogError> {
    let request = Command::HistoryView(HistoryViewRequest { view, zone });
    let reply = runtime.block_on(connection.request(Client::Cli, request))?;
    let Reply::HistoryText { text, cursor } = reply else {
        return Err(LogError::UnexpectedReply(kind_of(&reply)));
    };
    out.write_all(text.as_bytes()).map_err(LogError::Output)?;
    out.flush().map_err(LogError::Output)?;
    Ok(cursor)
}

/// Prints the view `view` through the daemon at `socket`, its times in `zone`; returns the cursor of a followed view.
///
/// # Errors
/// [`LogError::Daemon`] when the daemon cannot be reached or refuses the view, [`LogError::UnexpectedReply`] when it
/// answers with another reply, [`LogError::FollowRuntime`] when the runtime cannot be started, [`LogError::Output`] when
/// `out` refuses the text.
pub(crate) fn print(
    socket: &Path,
    view: HistoryView,
    zone: ViewZone,
    out: &mut impl Write,
) -> Result<Option<i64>, LogError> {
    let runtime = runtime()?;
    let mut connection = runtime.block_on(Connection::connect(socket))?;
    request(&runtime, &mut connection, view, zone, out)
}

/// Prints the first answer of `view(None)` through the daemon at `socket`, then every
/// [`super::rows::DAEMON_FOLLOW_PAUSE`] asks again with the returned cursor and prints what comes, until the
/// connection or stdout fails.
///
/// # Errors
/// [`LogError::Daemon`] when the daemon cannot be reached or refuses a view, [`LogError::UnexpectedReply`] when it
/// answers with another reply or without a cursor, [`LogError::FollowRuntime`] when the runtime cannot be started,
/// [`LogError::Output`] when `out` refuses the text.
pub(crate) fn follow(
    socket: &Path,
    mut view: impl FnMut(Option<i64>) -> HistoryView,
    zone: ViewZone,
    out: &mut impl Write,
) -> Result<(), LogError> {
    let runtime = runtime()?;
    let mut connection = runtime.block_on(Connection::connect(socket))?;
    let mut after = None;
    let mut first = true;
    loop {
        if !first {
            runtime.block_on(async { tokio::time::sleep(super::rows::DAEMON_FOLLOW_PAUSE).await });
        }
        first = false;
        let Some(cursor) = request(&runtime, &mut connection, view(after), zone, out)? else {
            return Err(LogError::UnexpectedReply("history_text"));
        };
        after = Some(cursor);
    }
}
