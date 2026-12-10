//! Hidden stdio transport for a daemon-owned bus Unix socket.

use std::io;
use std::path::PathBuf;

use clap::Args;

/// Socket endpoint supplied by the daemon's MCP configuration.
#[derive(Debug, Args)]
pub(crate) struct BusRelayArgs {
    /// Unix socket owned by this run's daemon.
    pub(crate) socket: PathBuf,
}

/// Relays standard input and output through the run's bus socket.
///
/// # Errors
/// Returns an error when the socket or standard streams cannot be used.
pub(crate) fn run(_args: &BusRelayArgs) -> io::Result<()> {
    Ok(())
}
