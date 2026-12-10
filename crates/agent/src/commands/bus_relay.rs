//! Hidden stdio transport for a daemon-owned bus Unix socket.

use std::io;
use std::path::PathBuf;

use clap::Args;
use thiserror::Error;

#[cfg(unix)]
mod transport;

/// Socket endpoint supplied by the daemon's MCP configuration.
#[derive(Debug, Args)]
pub(crate) struct BusRelayArgs {
    /// Unix socket owned by this run's daemon.
    pub(crate) socket: PathBuf,
}

/// Stream operation whose failure interrupted the relay.
#[derive(Debug, Clone, Copy)]
pub(crate) enum StreamOperation {
    /// Configuring nonblocking descriptors.
    Configure,
    /// Waiting for stream readiness.
    Wait,
    /// Reading standard input.
    ReadInput,
    /// Reading the bus socket.
    ReadSocket,
    /// Writing the bus socket.
    WriteSocket,
    /// Writing standard output.
    WriteOutput,
    /// Restoring inherited descriptor flags.
    Restore,
}

/// Why the relay could not connect or copy bytes.
#[derive(Debug, Error)]
pub(crate) enum RelayError {
    /// The daemon-owned socket was unreachable.
    #[error("cannot connect to bus socket {socket:?}")]
    Connect {
        /// Socket supplied by the MCP configuration.
        socket: PathBuf,
        /// Underlying connection failure.
        #[source]
        source: io::Error,
    },
    /// A standard stream or socket operation failed.
    #[error("cannot relay bus traffic during {operation:?}")]
    Stream {
        /// Operation that failed.
        operation: StreamOperation,
        /// Underlying stream failure.
        #[source]
        source: io::Error,
    },
}

/// Relays standard input and output through the run's bus socket until either input closes.
///
/// # Errors
/// [`RelayError`] when the socket or standard streams cannot be used.
#[cfg(unix)]
pub(crate) fn run(args: &BusRelayArgs) -> Result<(), RelayError> {
    transport::run(&args.socket)
}

/// Refuses Unix socket transport on platforms without Unix sockets.
#[cfg(not(unix))]
pub(crate) fn run(args: &BusRelayArgs) -> Result<(), RelayError> {
    Err(RelayError::Connect {
        socket: args.socket.clone(),
        source: io::Error::new(io::ErrorKind::Unsupported, "Unix sockets are unavailable"),
    })
}
