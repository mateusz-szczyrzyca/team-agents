//! The daemon's log records of the history, newest first, for the `/demon-logs` page.

use agent_core::local_time::Zone;
use agent_core::log::{LogEntry, LogLevel};
use agent_core::state::Timestamp;

use crate::html::Markup;

/// The number of records on one page of the log.
pub(crate) const PAGE_SIZE: usize = 200;

/// The lowest level a page shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MinLevel {
    /// Every record, `debug` included.
    All,
    /// The records of `info`, `warn` and `error`.
    Info,
    /// The records of `warn` and `error`.
    Warn,
}

impl MinLevel {
    /// Reads the `level` query value; an unknown or missing value shows every record.
    pub(crate) fn from_keyword(_keyword: &str) -> Self {
        Self::All
    }

    /// The query value that selects this level.
    pub(crate) fn keyword(self) -> &'static str {
        "all"
    }

    /// Whether a record of `_level` is shown at this level.
    pub(crate) fn keeps(self, _level: LogLevel) -> bool {
        false
    }
}

/// The filters and the page of the log, as the query string of the page says them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct View {
    /// The lowest level shown.
    pub(crate) level: MinLevel,
    /// The text a shown record contains, ignoring case; empty shows every text.
    pub(crate) text: String,
    /// The page shown, counted from one.
    pub(crate) page: usize,
}

impl View {
    /// Reads `level`, `q` and `page` from the query string; a missing or invalid value is its default.
    pub(crate) fn from_query(_query: Option<&str>) -> Self {
        Self {
            level: MinLevel::All,
            text: String::new(),
            page: 1,
        }
    }

    /// The query string that shows this view's filters on `page`, with the values percent-encoded.
    pub(crate) fn query(&self, _page: usize) -> String {
        String::new()
    }
}

/// The records of `entries` that `view` shows, newest first.
pub(crate) fn select<'a>(_entries: &'a [LogEntry], _view: &View) -> Vec<&'a LogEntry> {
    Vec::new()
}

/// The records of page `page` (counted from one) of `matching`, which is newest first.
pub(crate) fn page_of<'a>(_matching: &[&'a LogEntry], _page: usize) -> Vec<&'a LogEntry> {
    Vec::new()
}

/// The table of the records `view` shows, with its filter-free live refresh on the first page.
pub(crate) fn block(_entries: &[LogEntry], _view: &View, _zone: Zone, _now: Option<Timestamp>) -> Markup {
    crate::html::Html::new().finish()
}

#[cfg(test)]
mod tests;
