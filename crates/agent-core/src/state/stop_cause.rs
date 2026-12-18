//! Why the human or harness stopped a run, independently of its persisted end.

/// The actor or harness action that requested a run stop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopCause {
    /// The human requested the stop.
    Human,
    /// The run left work uncommitted after its reminders.
    CommitCut,
    /// The round exceeded its time limit.
    RoundOverdue,
    /// The coordinator's work moved to another lead.
    LeadShift,
    /// Another agent took over the task.
    Swap,
    /// Work outside the current round was interrupted.
    OutsideRound,
    /// A silent second opinion was stopped.
    SilentOpinion,
    /// An investigation was stopped.
    Investigation,
    /// A worker's run lasted past `[workers] seconds`.
    WorkerSeconds,
}

impl StopCause {
    /// The stable `snake_case` name stored in daemon logs.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Human => "human",
            Self::CommitCut => "commit_cut",
            Self::RoundOverdue => "round_overdue",
            Self::LeadShift => "lead_shift",
            Self::Swap => "swap",
            Self::OutsideRound => "outside_round",
            Self::SilentOpinion => "silent_opinion",
            Self::Investigation => "investigation",
            Self::WorkerSeconds => "worker_seconds",
        }
    }
}

impl std::fmt::Display for StopCause {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

#[cfg(test)]
mod tests;
