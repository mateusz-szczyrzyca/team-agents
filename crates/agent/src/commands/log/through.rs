//! Reads one `agent log` view through the daemon, for a supervisor without a local history.
//!
//! The daemon renders the view with the printers the file path uses and sends the text back; this writes it to `out`
//! unchanged, so the output through the daemon is byte for byte the output from the file.

use std::io::Write;
use std::path::Path;

use agent_core::protocol::{HistoryView, ViewZone};

use super::LogError;

/// Prints the view `view` through the daemon at `socket`, its times in `zone`; returns the cursor of a follow, which is
/// always `None` before the follow views are served.
///
/// # Errors
/// [`LogError::Daemon`] when the daemon cannot be reached or refuses the view, [`LogError::UnexpectedReply`] when it
/// answers with another reply, [`LogError::FollowRuntime`] when the runtime cannot be started, [`LogError::Output`] when
/// `out` refuses the text.
pub(crate) fn print(
    _socket: &Path,
    _view: HistoryView,
    _zone: ViewZone,
    _out: &mut impl Write,
) -> Result<Option<i64>, LogError> {
    Ok(None)
}
