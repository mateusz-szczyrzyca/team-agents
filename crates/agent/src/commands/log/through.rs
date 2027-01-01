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

/// Prints the view `view` through the daemon at `socket`, its times in `zone`; returns the cursor of a follow, which is
/// always `None` before the follow views are served.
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
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(LogError::FollowRuntime)?;
    let mut connection = runtime.block_on(Connection::connect(socket))?;
    let request = Command::HistoryView(HistoryViewRequest { view, zone });
    let reply = runtime.block_on(connection.request(Client::Cli, request))?;
    let Reply::HistoryText { text, .. } = reply else {
        return Err(LogError::UnexpectedReply(kind_of(&reply)));
    };
    out.write_all(text.as_bytes()).map_err(LogError::Output)?;
    out.flush().map_err(LogError::Output)?;
    Ok(None)
}
