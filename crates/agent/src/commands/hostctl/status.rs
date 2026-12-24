//! The report of `agent hostctl status`: what the daemon says about itself, and what a restart would cut.

use agent_core::protocol::Versions;

/// The line that tells the daemon's versions, or that it did not tell them.
pub(crate) fn daemon_line(_versions: Option<&Versions>) -> String {
    String::new()
}
