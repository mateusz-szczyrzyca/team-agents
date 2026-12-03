//! Daily prompt size statistics for the dashboard.
use agent_core::kinds::{CliKind, Role};
use agent_core::local_time::Zone;
use agent_core::prompt_stats::DayStats;
use agent_core::state::Timestamp;
use agent_runtime::history::{PromptRow, ReadError};
use std::collections::BTreeMap;
use std::sync::Arc;
use time::Date;

/// Daily summaries, separated by both filter dimensions.
type Daily = BTreeMap<Date, BTreeMap<(Role, CliKind), DayStats>>;
/// Prompt summaries retained by one router.
#[derive(Default)]
pub(crate) struct SizeCache;
impl SizeCache {
    /// Refreshes using an injected clock and history read.
    fn refresh_with(
        &mut self,
        _now: Timestamp,
        _zone: Zone,
        _load: impl FnOnce(Timestamp, Timestamp) -> Result<Vec<PromptRow>, ReadError>,
    ) -> Result<Arc<Daily>, ReadError> {
        Ok(Arc::new(BTreeMap::new()))
    }
}
#[cfg(test)]
mod tests;
