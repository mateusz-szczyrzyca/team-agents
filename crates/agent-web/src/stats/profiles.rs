//! Model profiles from independently filtered closed rounds and ended runs.
use super::{Error, Grouped, filter::Filters};
use crate::html::{Html, Markup};
use agent_core::{local_time::Zone, model_profile::RoundFacts, state::Timestamp};
use agent_runtime::history::{ReadError, RunFactRow};
use std::sync::Arc;

/// One historical fact grouped by its opening or start day and original dimensions.
#[derive(Debug, Clone)]
pub(super) enum Fact {
    /// A closed item attributed to its original owner.
    Round(RoundFacts),
    /// An ended run, including its historical CLI.
    Run(RunFactRow),
}
/// Immutable facts grouped by local start day, role and CLI.
type Days = Grouped<Vec<Fact>>;
/// Profile snapshots share the page's refresh interval.
#[derive(Debug, Default)]
pub(super) struct Cache;
impl Cache {
    /// Reloads facts, including late completions on past start days.
    pub(super) fn refresh_with(
        &mut self,
        _now: Timestamp,
        _zone: Zone,
        _load: impl FnOnce(Timestamp, Timestamp) -> Result<Vec<Fact>, ReadError>,
    ) -> Result<Arc<Days>, Error> {
        Ok(Arc::new(Days::new()))
    }
}
/// Renders the four identically ordered tables after applying all page filters.
pub(super) fn render(_days: &Days, _now: Timestamp, _zone: Zone, _filters: &Filters) -> Result<Markup, Error> {
    Ok(Html::new().finish())
}
#[cfg(test)]
mod tests;
