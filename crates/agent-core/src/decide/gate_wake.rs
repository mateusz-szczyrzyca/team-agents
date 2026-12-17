//! Which text wakes a member or coordinator whose gate ended after its run did: the usual one, or the one that tells it
//! a worker reads the log of a failed gate first.

/// Whether the gate that ended passed or failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GateEnd {
    /// The gate passed.
    Passed,
    /// The gate failed, timed out or found a census mismatch.
    Failed,
}

/// Whether `[workers] gate_triage` is on in the configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TriageSetting {
    /// The key is `false` (the default): the holder reads the log itself.
    Off,
    /// The key is `true`.
    On,
}

/// Whether the configuration has at least one worker agent to give the log to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkerPool {
    /// No worker agent is configured: nothing can be given to a worker.
    Empty,
    /// At least one worker agent is configured.
    Configured,
}

/// The text a wake of a member or coordinator is sent with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GateWakeText {
    /// The text of a gate that ended after the run: the holder reads its log itself.
    Usual,
    /// The text of a failed gate that a worker reads first: the holder waits for the worker's report.
    Triage,
}

/// Chooses the wake text of a gate that ended after its member's or coordinator's run.
///
/// Only a failed gate is triaged, and only when the key is on and a worker agent exists; every other case keeps the
/// usual text, so a refused or absent worker never keeps the holder asleep.
#[must_use]
pub const fn text_for(end: GateEnd, triage: TriageSetting, workers: WorkerPool) -> GateWakeText {
    match (end, triage, workers) {
        (GateEnd::Failed, TriageSetting::On, WorkerPool::Configured) => GateWakeText::Triage,
        (GateEnd::Failed, TriageSetting::On, WorkerPool::Empty)
        | (GateEnd::Failed, TriageSetting::Off, WorkerPool::Empty | WorkerPool::Configured)
        | (GateEnd::Passed, TriageSetting::On | TriageSetting::Off, WorkerPool::Empty | WorkerPool::Configured) => {
            GateWakeText::Usual
        }
    }
}

#[cfg(test)]
mod tests;
