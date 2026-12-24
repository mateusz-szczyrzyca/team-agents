//! `agent hostctl serve`: the service that answers the verbs of the host side on its socket, one request at a time.

use std::sync::Mutex;

use agent_core::hostctl::{HostConfig, HostVerb};

#[cfg(test)]
mod tests;

/// Why the service stopped.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ServeError {}

/// Serves the socket of `config` until the service is stopped.
///
/// # Errors
/// [`ServeError`] when the socket cannot be served.
pub(crate) async fn run(_config: &HostConfig) -> Result<(), ServeError> {
    Ok(())
}

/// The single-flight slot: at most one request runs at a time, and the slot names the verb that runs.
#[derive(Debug)]
pub(crate) struct Slot {
    /// The verb that runs, if one does.
    running: Mutex<Option<HostVerb>>,
}

/// Holds the slot for one request; the slot is free again when the guard is dropped.
#[derive(Debug)]
pub(crate) struct SlotGuard;

impl Slot {
    /// A free slot.
    pub(crate) fn new() -> Self {
        Self {
            running: Mutex::new(None),
        }
    }

    /// Takes the slot for a request of `verb`.
    ///
    /// # Errors
    /// The verb that runs, when another request holds the slot.
    pub(crate) fn try_take(&self, _verb: HostVerb) -> Result<SlotGuard, HostVerb> {
        Err(_verb)
    }
}
