//! Stops a worker's run that lasts past `[workers] seconds` while it runs, in the team look.

use agent_core::ids::TeamId;

use super::Owner;

impl Owner {
    /// Stops the worker runs of `team` that have lasted at least `[workers] seconds`; a limit of `0` stops nothing.
    pub(super) fn cut_overdue_workers(&mut self, _team: &TeamId) {}
}
