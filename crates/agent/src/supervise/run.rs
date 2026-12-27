//! The loop of `agent supervise`: it reads the daemon's events, asks `agent_core::supervise` whether each one starts a
//! model run, and runs the model through a [`ModelRun`] while the events of the run keep arriving.

use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use agent_core::protocol::{ControlToken, EventKind};
use agent_core::supervise::{Limits, Step, Supervision, WakeEvent};

/// Why the loop ended with an error.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "the command that runs the loop is wired in step 3.5")
)]
#[derive(Debug, thiserror::Error)]
pub(crate) enum LoopError {
    /// The loop could not connect to the daemon, subscribe or read the events.
    #[error("the supervisor cannot follow the daemon's events")]
    Link(#[source] super::socket::LinkError),
    /// A model run failed; the loop stops so the unit's restart shows the failure.
    #[error("the supervisor's model run failed")]
    Run(#[source] RunFailure),
}

/// Why one model run failed.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "the command that runs the loop is wired in step 3.5")
)]
#[derive(Debug, thiserror::Error)]
pub(crate) enum RunFailure {
    /// The model run could not be started or ended with an error.
    #[error("the supervisor's model run failed: {reason}")]
    #[cfg_attr(
        test,
        expect(
            dead_code,
            reason = "the failure is built only by the model run of step 3.4, not by the tests"
        )
    )]
    Failed {
        /// What went wrong, for the human.
        reason: String,
    },
}

/// One model run of a supervisor, started with the events that woke it.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "the command that runs the loop is wired in step 3.5")
)]
pub(crate) trait ModelRun: Send + Sync + 'static {
    /// Runs the model once with `events`, and returns when the run ends.
    ///
    /// # Errors
    /// [`RunFailure`] when the run cannot be started or ends with an error.
    fn run(&self, events: Vec<WakeEvent>) -> impl Future<Output = Result<(), RunFailure>> + Send;
}

/// The wake-up of a daemon event, or `None` when the event wakes no supervisor.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "the command that runs the loop is wired in step 3.5")
)]
#[must_use]
pub(crate) fn wake_of(kind: &EventKind) -> Option<WakeEvent> {
    match kind {
        EventKind::QuestionAsked { .. } => Some(WakeEvent::Question),
        EventKind::TeamStarted { .. }
        | EventKind::TeamUpdated { .. }
        | EventKind::TaskStatus { .. }
        | EventKind::RoundOpened { .. }
        | EventKind::RoundClosed { .. }
        | EventKind::ItemStatus { .. }
        | EventKind::RunStarted { .. }
        | EventKind::RunEnded { .. }
        | EventKind::QuestionAnswered { .. }
        | EventKind::PullRequestOpened { .. }
        | EventKind::ReviewSubmitted { .. }
        | EventKind::GateFinished { .. }
        | EventKind::Controlled { .. } => None,
    }
}

#[cfg_attr(
    not(test),
    expect(dead_code, reason = "the command that runs the loop is wired in step 3.5")
)]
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
    let mut link = super::socket::SupervisorLink::connect(socket, token)
        .await
        .map_err(LoopError::Link)?;
    link.subscribe().await.map_err(LoopError::Link)?;
    let clock = Instant::now();
    let mut supervision = Supervision::new(limits);
    while let Some(event) = link.next_event().await.map_err(LoopError::Link)? {
        let Some(wake) = wake_of(&event.event) else {
            continue;
        };
        let mut step = supervision.offer(clock.elapsed(), wake);
        while let Step::Start(events) = step {
            runner.run(events).await.map_err(LoopError::Run)?;
            step = supervision.finish(clock.elapsed());
        }
    }
    Ok(())
}
