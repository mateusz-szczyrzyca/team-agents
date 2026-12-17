//! Whether publication of a round waits for the worker's checklist report, asks for it first, or goes on: the decision
//! that the daemon takes from what it found on the bus, pure and without I/O.

/// What the daemon found about the checklist of a round's pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChecklistState {
    /// No checklist is configured for the repository, or there is no worker to read it.
    Off,
    /// The checklist is configured but no request for this pass exists yet.
    NotAsked,
    /// The request is still out. `waited_minutes` is `None` when the daemon does not know when it asked (after a restart).
    Out {
        /// Minutes since the request was made; `None` when that moment is unknown.
        waited_minutes: Option<u64>,
    },
    /// The request ended, with a report or without one.
    Ended,
}

/// What publication does next with the checklist of a pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChecklistStep {
    /// Go on without waiting for a checklist.
    Publish,
    /// Ask a worker for the checklist first.
    Ask,
    /// Hold the round: the worker's report is still due.
    Wait,
}

/// Decides the next step of publication from the state of the checklist and the limit in minutes.
///
/// A limit of `0` means the checklist is not waited for at all; an unknown age of a request is not waited for either,
/// because the daemon cannot tell whether the limit has passed.
#[must_use]
pub fn checklist_step(state: ChecklistState, limit_minutes: u32) -> ChecklistStep {
    if limit_minutes == 0 {
        return ChecklistStep::Publish;
    }
    match state {
        ChecklistState::Off | ChecklistState::Ended => ChecklistStep::Publish,
        ChecklistState::NotAsked => ChecklistStep::Ask,
        ChecklistState::Out { waited_minutes: None } => ChecklistStep::Publish,
        ChecklistState::Out {
            waited_minutes: Some(minutes),
        } => {
            if minutes < u64::from(limit_minutes) {
                ChecklistStep::Wait
            } else {
                ChecklistStep::Publish
            }
        }
    }
}

/// The first line of a checklist request, the only key by which the daemon finds it on the bus.
///
/// `items` names the round's items and `stage` is `first round` or `fix pass {n}`. The head commit is not part of the
/// title, so a fix of the lead after the report does not start a second checklist for the same pass.
#[must_use]
pub fn checklist_title(items: &str, stage: &str) -> String {
    format!("Checklist before the review of {items}, {stage}")
}

#[cfg(test)]
mod tests;
