//! One daemon-owned listener and serial bus process per sandboxed run.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use tokio_util::sync::CancellationToken;

/// Inputs selected before launching a sandboxed run.
#[derive(Clone)]
pub(super) struct Inputs {
    /// Trusted bus executable.
    program: PathBuf,
    /// Environment built from the daemon allow-list.
    environment: BTreeMap<OsString, OsString>,
}

/// The listener and its serial connection task.
pub(super) struct Host;

impl Host {
    /// Binds a private socket before starting the CLI.
    async fn bind(
        _inputs: Inputs,
        _socket: &Path,
        _arguments: Vec<OsString>,
        _cancel: CancellationToken,
    ) -> std::io::Result<Self> {
        Err(std::io::Error::other("host not implemented"))
    }

    /// Cancels and joins the connection task, reaping every process before unlinking.
    async fn stop(self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The socket namespace is owned by the daemon and never a writable run place.
fn socket_path(home: &Path, task: &str) -> std::io::Result<PathBuf> {
    Ok(home.join("sockets").join(format!("bus-{task}.sock")))
}

#[cfg(test)]
mod tests;
