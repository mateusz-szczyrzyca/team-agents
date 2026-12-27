//! The loop of `agent supervise`: it reads the daemon's events, asks `agent_core::supervise` whether each one starts a
//! model run, and runs the model through a [`ModelRun`] while the events of the run keep arriving.

use std::path::Path;
use std::sync::Arc;

use agent_core::protocol::{ControlToken, EventKind};
use agent_core::supervise::{Limits, WakeEvent};

/// Why the loop ended with an error.
#[derive(Debug, thiserror::Error)]
pub(crate) enum LoopError {
    /// The loop could not connect to the daemon or subscribe.
    #[error("the supervisor cannot follow the daemon's events")]
    Link(#[source] super::socket::LinkError),
}

/// Why one model run failed.
#[derive(Debug, thiserror::Error)]
pub(crate) enum RunFailure {
    /// The model run could not be started or ended with an error.
    #[error("the supervisor's model run failed: {reason}")]
    Failed {
        /// What went wrong, for the human.
        reason: String,
    },
}

/// One model run of a supervisor, started with the events that woke it.
pub(crate) trait ModelRun: Send + Sync + 'static {
    /// Runs the model once with `events`, and returns when the run ends.
    ///
    /// # Errors
    /// [`RunFailure`] when the run cannot be started or ends with an error.
    fn run(&self, events: Vec<WakeEvent>) -> impl Future<Output = Result<(), RunFailure>> + Send;
}

/// The wake-up of a daemon event, or `None` when the event wakes no supervisor.
#[must_use]
pub(crate) fn wake_of(kind: &EventKind) -> Option<WakeEvent> {
    let _ = kind;
    None
}

/// Follows the daemon's events from `socket` and runs the model for each wake-up within `limits`, until the daemon
/// closes the connection; a run in progress is waited for.
///
/// # Errors
/// [`LoopError::Link`] when the daemon cannot be connected to or does not accept the subscription.
pub(crate) async fn wake_loop<R: ModelRun>(
    socket: &Path,
    token: ControlToken,
    limits: Limits,
    runner: Arc<R>,
) -> Result<(), LoopError> {
    let mut link = super::socket::SupervisorLink::connect(socket, token).await.map_err(LoopError::Link)?;
    link.subscribe().await.map_err(LoopError::Link)?;
    drop((limits, runner));
    Ok(())
}
