//! The input tokens of the first model call of the runs, as the CLIs reported them.
use agent_core::kinds::Role;
use std::collections::BTreeMap;

/// The reported first-context tokens of the runs of one group on one day: the runs with a value and their sum.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Reported {
    /// Runs whose CLI reported the tokens of the first model call.
    runs: u64,
    /// Sum of those tokens.
    tokens: u64,
}
impl Reported {
    /// Counts one run whose first model call had `tokens` tokens of context.
    pub(super) fn record(&mut self, tokens: u64) {
        self.runs = self.runs.saturating_add(1);
        self.tokens = self.tokens.saturating_add(tokens);
    }
    /// Adds the runs counted in `other`.
    pub(super) fn merge(&mut self, other: Self) {
        self.runs = self.runs.saturating_add(other.runs);
        self.tokens = self.tokens.saturating_add(other.tokens);
    }
    /// The average tokens of the runs with a value; none when no run had one.
    pub(super) fn average(self) -> Option<u64> {
        self.tokens().checked_div(self.runs())
    }
    /// Runs with a value.
    pub(super) fn runs(self) -> u64 {
        self.runs
    }
    /// Sum of their tokens.
    pub(super) fn tokens(self) -> u64 {
        self.tokens
    }
}
/// The reported tokens of one day per role, after the role and cli filters.
pub(super) type ReportedDay = BTreeMap<Role, Reported>;
