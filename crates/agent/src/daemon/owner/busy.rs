//! The owner's slow steps: a step of its loop that runs longer than [`OWNER_BUSY_SECONDS`] is logged with its name,
//! so that a request which waited for it (such as `agent status`) has a visible cause.

use agent_core::state::Timestamp;

use super::{Message, Owner};

/// Whole seconds a step may take before the owner logs it as `owner_busy`: a request waits for a step, so a shorter
/// step is not worth a warning.
pub(super) const OWNER_BUSY_SECONDS: i64 = 10;

/// One step of the owner's loop, as the `owner_busy` log names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum OwnerStep {
    /// The block before the owner waits: retention, idle checks, the team looks and the starts of queued runs.
    Pass,
    /// The periodic tick: heartbeat, wake-ups, lead shifts and the marking of the teams to look at.
    Tick,
    /// A socket request, with the protocol name of its command (`status`, `answer`, ...).
    Request(&'static str),
    /// An answer request whose split interpretation is written back.
    Answer,
    /// A subscription to the team events.
    Subscribe,
    /// The refusals of git calls that a task reported.
    GitRefusals,
    /// The answers of a gate that was waiting for one.
    GateAnswer,
    /// The census of the tests of a finished check.
    Census,
    /// The end of a run, and what it told the bus.
    RunEnd,
    /// The report of a run that finished, read from its files.
    Report,
    /// A job that writes files on the disk.
    DiskJob,
    /// A batch of checks of the rounds.
    CheckBatch,
    /// A check requested by a socket request.
    RequestCheck,
}

impl OwnerStep {
    /// The step's name in the log: `snake_case`, the same for every variant of one kind.
    #[must_use]
    pub(super) const fn as_str(self) -> &'static str {
        let _ = self;
        ""
    }

    /// The protocol name of the command, for [`OwnerStep::Request`] only.
    #[must_use]
    pub(super) const fn command(self) -> Option<&'static str> {
        None
    }

    /// The step that handles `message` in the owner's inbox.
    #[must_use]
    pub(super) fn of(_message: &Message) -> Self {
        Self::Pass
    }
}

impl Owner {
    /// Logs `owner_busy` when the step that ran from `started` to `ended` took more than [`OWNER_BUSY_SECONDS`].
    pub(super) fn note_busy(&self, _step: OwnerStep, _started: Timestamp, _ended: Timestamp) {}
}

#[cfg(test)]
mod tests;
