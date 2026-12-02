//! Whether a run may go on: nothing runs that `agent status --running` would not show, so a task other than its team's
//! coordinator runs only inside an open round.

/// What a task is to the rule: the coordinator plans and opens rounds, so it may run outside one; every other task is
/// there for the work of a round.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunRole {
    /// The first task of the team's roster.
    Coordinator,
    /// Any other task of the team: a member, a reviewer, a worker, an investigator or a solo agent that is not first.
    Other,
}

/// Whether the run of a task is permitted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunPermit {
    /// The run may start or go on.
    Allowed,
    /// The task is in no open round and is not the coordinator: its run is stopped.
    OutsideRound,
}

/// The permit of a task that has `role` and is, or is not, in an open round.
#[must_use]
pub const fn run_permit(role: RunRole, in_open_round: bool) -> RunPermit {
    match (role, in_open_round) {
        (RunRole::Other, false) => RunPermit::OutsideRound,
        (RunRole::Coordinator, _) | (RunRole::Other, true) => RunPermit::Allowed,
    }
}

#[cfg(test)]
mod tests;
