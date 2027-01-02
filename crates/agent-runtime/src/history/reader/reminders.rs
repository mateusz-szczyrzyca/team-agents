//! The rows of the reminders for `agent log --reminders`: the daemon's log events about reminding a run to commit or
//! telling a session its context is large, each with the model of its run.

use std::cell::Cell;
use std::collections::HashMap;
use std::str::FromStr;

use agent_core::decide::reminders::{ReminderKind, ReminderRow};
use agent_core::ids::{AgentName, RunId};
use agent_core::log::{LogEntry, LogEvent};
use agent_core::state::Timestamp;

use super::query::{LogFilter, LogWindow};
use super::{Bound, ReadError, Reader, Row_, take};

/// The log events that make rows of the table, and the kind of row each makes.
const EVENTS: [(LogEvent, ReminderKind); 4] = [
    (LogEvent::CommitReminded, ReminderKind::Commit),
    (LogEvent::ContextReminded, ReminderKind::Context),
    (LogEvent::CommitFollowed, ReminderKind::Followed),
    (LogEvent::CommitCut, ReminderKind::Cut),
];

/// The table the rows are read from, for the errors.
const TABLE: &str = "daemon_logs";

impl Reader {
    /// The rows of the log events `commit_reminded`, `context_reminded`, `commit_followed` and `commit_cut`, oldest
    /// first, each with the agent of its field `agent` and the model of the run it names; a history without a log
    /// has none.
    ///
    /// # Errors
    /// [`ReadError::Query`] when the log or the runs cannot be read; [`ReadError::Value`] when a row of these events
    /// has no valid `agent`, or a `commit_followed` row has no whole `minutes`.
    pub fn reminder_rows(&self) -> Result<Vec<ReminderRow>, ReadError> {
        self.reminder_rows_since(None, &|| false)
    }

    /// The rows of the log events of [`reminder_rows`](Self::reminder_rows) at or after `since`, stopping when
    /// `cancelled` is true.
    ///
    /// # Errors
    /// [`ReadError::Cancelled`] when `cancelled` is true; otherwise as [`reminder_rows`](Self::reminder_rows).
    pub fn reminder_rows_since(
        &self,
        since: Option<Timestamp>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Vec<ReminderRow>, ReadError> {
        self.reminder_rows_since_limit(since, None, cancelled)
    }

    /// The rows of the log events of [`reminder_rows`](Self::reminder_rows) at or after `since`, within `limit`
    /// bytes and stopping when `cancelled` is true.
    ///
    /// # Errors
    /// [`ReadError::TooLarge`] when the rows pass the budget; [`ReadError::Cancelled`] when `cancelled` is true;
    /// otherwise as [`reminder_rows`](Self::reminder_rows).
    pub fn reminder_rows_since_within(
        &self,
        since: Option<Timestamp>,
        limit: usize,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Vec<ReminderRow>, ReadError> {
        self.reminder_rows_since_limit(since, Some(limit), cancelled)
    }

    /// The rows of the reminder events at or after `since`, within `limit` bytes when given.
    fn reminder_rows_since_limit(
        &self,
        since: Option<Timestamp>,
        limit: Option<usize>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Vec<ReminderRow>, ReadError> {
        if cancelled() {
            return Err(ReadError::Cancelled);
        }
        let used = Cell::new(0usize);
        let bound = limit.map(|limit| Bound {
            used: &used,
            limit,
            probe: cancelled,
        });
        let mut models: HashMap<RunId, Option<String>> = HashMap::new();
        let mut rows = Vec::new();
        for (event, kind) in EVENTS {
            if cancelled() {
                return Err(ReadError::Cancelled);
            }
            let filter = LogFilter {
                event: Some(event),
                since,
                ..LogFilter::default()
            };
            let window = LogWindow::After { id: 0, limit: u32::MAX };
            for entry in self.log_rows_within(&filter, window, bound)? {
                if cancelled() {
                    return Err(ReadError::Cancelled);
                }
                let model = self.cached_model_of(entry.run(), &mut models)?;
                let row = row_of(&entry, kind, model)?;
                if bound.is_some() {
                    let bytes = 128 + row.agent.as_str().len() + row.model.as_deref().map_or(0, str::len) + 32;
                    take(bound, bytes)?;
                }
                rows.push(row);
            }
        }
        rows.sort_by_key(|row| row.at);
        Ok(rows)
    }

    /// The model of `run`, read once for each run: `models` keeps what was read. None for an entry of no run.
    fn cached_model_of(
        &self,
        run: Option<&RunId>,
        models: &mut HashMap<RunId, Option<String>>,
    ) -> Result<Option<String>, ReadError> {
        let Some(run) = run else {
            return Ok(None);
        };
        if let Some(model) = models.get(run) {
            return Ok(model.clone());
        }
        let model = self.model_of(run)?;
        models.insert(run.clone(), model.clone());
        Ok(model)
    }

    /// The model the run `run` was started with; none when its record has none or the history has no record of it.
    fn model_of(&self, run: &RunId) -> Result<Option<String>, ReadError> {
        Ok(self
            .run(run)?
            .and_then(|row| row.start.value.agent.model)
            .map(|model| model.as_str().to_owned()))
    }
}

/// The row of `entry`, an event of `kind` of a run of `model`.
fn row_of(entry: &LogEntry, kind: ReminderKind, model: Option<String>) -> Result<ReminderRow, ReadError> {
    let here = Row_::of(TABLE, entry.id().to_string());
    let agent = entry
        .fields()
        .get("agent")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| here.rule("fields", "a reminder event names its agent"))?;
    let agent = here.value("fields", AgentName::from_str(agent))?;
    let minutes = match kind {
        ReminderKind::Followed => Some(
            entry
                .fields()
                .get("minutes")
                .and_then(serde_json::Value::as_u64)
                .ok_or_else(|| here.rule("fields", "a followed reminder has its whole minutes"))?,
        ),
        ReminderKind::Commit | ReminderKind::Context | ReminderKind::Cut => None,
    };
    Ok(ReminderRow {
        at: entry.at(),
        kind,
        agent,
        model,
        minutes,
    })
}

#[cfg(test)]
mod tests;
