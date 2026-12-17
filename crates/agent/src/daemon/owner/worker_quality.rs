//! Refreshes pool worker quality from recent request outcomes and holder ratings.

use super::Owner;
use agent_core::state::Timestamp;

impl Owner {
    /// Refreshes the pool judgement when its cached evidence is due.
    pub(super) async fn refresh_poor_workers(&mut self, _now: Timestamp) {}
}
