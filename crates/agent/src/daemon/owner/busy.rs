//! The owner's slow steps: a step of its loop that runs longer than [`OWNER_BUSY_SECONDS`] is logged with its name,
//! so that a request which waited for it (such as `agent status`) has a visible cause.

use agent_core::log::LogEvent;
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
    /// The answer of an after-merge stage job.
    StageAnswer,
    /// The census of the tests of a finished check.
    Census,
    /// The end of a run, and what it told the bus.
    RunEnd,
    /// A worker-request lookup whose answer came from the bus subprocess.
    WorkerRequests,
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
        match self {
            Self::Pass => "pass",
            Self::Tick => "tick",
            Self::Request(_) => "request",
            Self::Answer => "answer",
            Self::Subscribe => "subscribe",
            Self::GitRefusals => "git_refusals",
            Self::GateAnswer => "gate_answer",
            Self::StageAnswer => "stage_answer",
            Self::Census => "census",
            Self::RunEnd => "run_end",
            Self::WorkerRequests => "worker_request_lookup",
            Self::Report => "report",
            Self::DiskJob => "disk_job",
            Self::CheckBatch => "check_batch",
            Self::RequestCheck => "request_check",
        }
    }

    /// The protocol name of the command, for [`OwnerStep::Request`] only.
    #[must_use]
    pub(super) const fn command(self) -> Option<&'static str> {
        match self {
            Self::Request(command) => Some(command),
            Self::Pass
            | Self::Tick
            | Self::Answer
            | Self::Subscribe
            | Self::GitRefusals
            | Self::GateAnswer
            | Self::StageAnswer
            | Self::Census
            | Self::RunEnd
            | Self::WorkerRequests
            | Self::Report
            | Self::DiskJob
            | Self::CheckBatch
            | Self::RequestCheck => None,
        }
    }

    /// The step that handles `message` in the owner's inbox.
    #[must_use]
    pub(super) fn of(message: &Message) -> Self {
        match message {
            Message::Request { command, .. } => Self::Request(command.name()),
            Message::Answer { .. } => Self::Answer,
            Message::Stop { .. } => Self::Request("stop"),
            Message::CheckAction { .. } | Message::RecordAction { .. } => Self::Request("room_action"),
            Message::Subscribe { .. } => Self::Subscribe,
        }
    }
}

impl Owner {
    /// Logs `owner_busy` when the step that ran from `started` to `ended` took more than [`OWNER_BUSY_SECONDS`].
    #[expect(
        clippy::unused_self,
        reason = "the step is timed by the owner's loop and logged through the owner, as the other owner events are"
    )]
    pub(super) fn note_busy(&self, step: OwnerStep, started: Timestamp, ended: Timestamp) {
        let seconds = (ended.as_utc() - started.as_utc()).whole_seconds();
        if seconds <= OWNER_BUSY_SECONDS {
            return;
        }
        tracing::warn!(
            event = LogEvent::OwnerBusy.as_str(),
            step = step.as_str(),
            command = step.command(),
            seconds,
            "a step of the daemon's owner took longer than {OWNER_BUSY_SECONDS} seconds; requests waited for it"
        );
    }
}

#[cfg(test)]
mod tests;
