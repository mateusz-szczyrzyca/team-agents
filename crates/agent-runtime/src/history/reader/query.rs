//! Bounded, intersecting queries over the daemon log.

use agent_core::ids::SupervisorName;
use agent_core::ids::{AgentName, RoundId, RunId, TaskId, TeamId};
use agent_core::log::{LogEntry, LogEvent, LogLevel};
use agent_core::protocol::HistoryQuery;
use agent_core::state::Timestamp;

use rusqlite::{params_from_iter, types::Value};

use super::{Limit, ReadError, Reader, decode_daemon_log, query, take};
use crate::history::codec::{time_key, time_key_sql};
use crate::history::migrate::version_of;
use crate::history::schema::DAEMON_LOGS_VERSION;

/// UTC text padded to nanoseconds, so text order is timestamp order.
const TIME_KEY: &str = time_key_sql!("l.at");

/// The estimated stored bytes of one daemon log row and its rounds, plus slack for its numbers.
const LOG_ROW_BYTES_SQL: &str = "256 + octet_length(l.first_at) + octet_length(l.at) + octet_length(l.level) \
    + octet_length(l.module) + octet_length(l.event) + COALESCE(octet_length(l.team), 0) \
    + COALESCE(octet_length(l.task), 0) + COALESCE(octet_length(l.run), 0) \
    + octet_length(l.message) + octet_length(l.fields) + octet_length(l.cut) \
    + COALESCE((SELECT SUM(COALESCE(octet_length(d.round), 0) + 64) FROM daemon_log_rounds d WHERE d.log = l.id), 0)";

/// SQL and its bound values; only fixed fragments enter the SQL text.
#[derive(Debug)]
struct Selection {
    /// Predicates combined with AND.
    predicates: Vec<String>,
    /// Values in placeholder order.
    values: Vec<Value>,
}

impl Selection {
    fn add(&mut self, predicate: &str, value: impl Into<Value>) {
        self.predicates.push(predicate.to_owned());
        self.values.push(value.into());
    }

    fn new(filter: &LogFilter) -> Self {
        let mut selection = Self {
            predicates: Vec::new(),
            values: Vec::new(),
        };
        for (predicate, value) in [
            ("l.team = ?", filter.team.as_ref().map(ToString::to_string)),
            (
                "l.id IN (SELECT log FROM daemon_log_rounds WHERE round = ?)",
                filter.round.as_ref().map(ToString::to_string),
            ),
            ("l.task = ?", filter.task.as_ref().map(ToString::to_string)),
            ("l.run = ?", filter.run.as_ref().map(ToString::to_string)),
            (
                "l.run IN (SELECT run FROM runs WHERE agent = ?)",
                filter.agent.as_ref().map(ToString::to_string),
            ),
            ("l.level = ?", filter.level.map(|v| v.to_string())),
            ("l.event = ?", filter.event.map(|v| v.to_string())),
        ] {
            if let Some(value) = value {
                selection.add(predicate, value);
            }
        }
        if let Some(at) = filter.since {
            selection.add(&format!("({TIME_KEY}) >= ?"), time_key(at));
        }
        if let Some(at) = filter.until {
            selection.add(&format!("({TIME_KEY}) <= ?"), time_key(at));
        }
        if let Some(supervisor) = &filter.supervisor {
            selection.add("l.event = ?", LogEvent::SupervisorRequested.to_string());
            selection.add("json_extract(l.fields, '$.name') = ?", supervisor.to_string());
        }
        selection
    }
}

/// Optional predicates; every supplied predicate must match.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LogFilter {
    /// Literal phrase searched across recorded text.
    pub grep: Option<String>,
    /// Owning team.
    pub team: Option<TeamId>,
    /// Associated round.
    pub round: Option<RoundId>,
    /// Task that emitted the entry.
    pub task: Option<TaskId>,
    /// Run that emitted the entry.
    pub run: Option<RunId>,
    /// Agent of the recorded run.
    pub agent: Option<AgentName>,
    /// Exact severity, rather than a severity threshold.
    pub level: Option<LogLevel>,
    /// Exact event kind.
    pub event: Option<LogEvent>,
    /// Inclusive lower timestamp bound.
    pub since: Option<Timestamp>,
    /// Inclusive upper timestamp bound.
    pub until: Option<Timestamp>,
    /// Only the supervisor requests whose credential carried this supervisor's name.
    pub supervisor: Option<SupervisorName>,
}
impl From<&HistoryQuery> for LogFilter {
    fn from(query: &HistoryQuery) -> Self {
        Self {
            grep: query.grep.clone(),
            team: query.team.clone(),
            round: query.round.clone(),
            task: query.task.clone(),
            run: query.run.clone(),
            agent: query.agent.clone(),
            level: query.level,
            event: query.event,
            since: query.since,
            until: query.until,
            supervisor: query.supervisor.clone(),
        }
    }
}

/// A bounded window in insertion order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogWindow {
    /// The newest rows, returned oldest first; zero returns none.
    Newest(u32),
    /// Rows strictly after the durable ID, at most the given count.
    After {
        /// Last consumed ID; zero starts at the beginning.
        id: i64,
        /// Maximum rows in this page.
        limit: u32,
    },
    /// The newest rows strictly before the durable ID, returned oldest first.
    Before {
        /// Exclusive upper ID.
        id: i64,
        /// Maximum rows in this page.
        limit: u32,
    },
}

impl Reader {
    /// Greatest log ID ever allocated, including rows removed by retention.
    ///
    /// # Errors
    /// [`ReadError`] when the database cannot be queried.
    pub fn log_cursor(&self) -> Result<i64, ReadError> {
        let snapshot = self.snapshot("daemon_logs")?;
        let version = version_of(&snapshot).map_err(query("daemon_logs"))?;
        if version < DAEMON_LOGS_VERSION {
            return Ok(0);
        }
        let sql = if version >= 6 {
            "SELECT value FROM history_cursors WHERE name = 'daemon_logs'"
        } else {
            "SELECT coalesce(max(id), 0) FROM daemon_logs"
        };
        snapshot
            .query_row(sql, [], |row| row.get(0))
            .map_err(query("daemon_logs"))
    }

    /// Reads one snapshot with all filters intersected, in insertion order.
    ///
    /// # Errors
    /// [`ReadError`] when the database or a selected row is invalid.
    pub fn log_rows(&self, filter: &LogFilter, window: LogWindow) -> Result<Vec<LogEntry>, ReadError> {
        self.log_rows_within(filter, window, None)
    }

    /// Reads one snapshot with all filters intersected, in insertion order, within `limit` bytes when given.
    ///
    /// # Errors
    /// [`ReadError`] when the database or a selected row is invalid, the rows pass the budget, or the read is
    /// cancelled.
    pub(super) fn log_rows_within(
        &self,
        filter: &LogFilter,
        window: LogWindow,
        limit: Limit<'_>,
    ) -> Result<Vec<LogEntry>, ReadError> {
        let snapshot = self.snapshot("daemon_logs")?;
        let version = version_of(&snapshot).map_err(query("daemon_logs"))?;
        if version < DAEMON_LOGS_VERSION {
            return Ok(Vec::new());
        }
        if filter.grep.is_some() && version < 5 {
            return Ok(Vec::new());
        }
        if limit.is_some() {
            let (sum_sql, sum_values) = log_bytes_query(filter, window);
            // Read-only access never upgrades an older history; its pre-search schema has no time index.
            let sum_sql = if version < 5 {
                sum_sql.replace(" INDEXED BY daemon_logs_by_time", "")
            } else {
                sum_sql
            };
            let bytes: i64 = snapshot
                .query_row(&sum_sql, params_from_iter(sum_values), |row| row.get(0))
                .map_err(query("daemon_logs"))?;
            let bytes = usize::try_from(bytes).unwrap_or(usize::MAX);
            take(limit, bytes)?;
        }
        let (sql, values) = log_query(filter, window);
        // Read-only access never upgrades an older history; its pre-search schema has no time index.
        let sql = if version < 5 {
            sql.replace(" INDEXED BY daemon_logs_by_time", "")
        } else {
            sql
        };
        let mut statement = snapshot.prepare(&sql).map_err(query("daemon_logs"))?;
        let mut rows = statement
            .query(params_from_iter(values))
            .map_err(query("daemon_logs"))?;
        let mut entries = Vec::new();
        while let Some(row) = rows.next().map_err(query("daemon_logs"))? {
            if limit.is_some_and(|bound| (bound.probe)()) {
                return Err(ReadError::Cancelled);
            }
            entries.push(decode_daemon_log(&snapshot, row)?);
        }
        if matches!(window, LogWindow::Newest(_) | LogWindow::Before { .. }) {
            entries.reverse();
        }
        Ok(entries)
    }
}

/// The prefix, predicates, order and limit shared by a log query and its byte sum.
struct LogPlan {
    /// The CTE prefix when a text search is given.
    prefix: &'static str,
    /// The predicates and their values; the limit value is appended by the caller.
    selection: Selection,
    /// The SQL order of the rows.
    order: &'static str,
    /// The most rows selected.
    limit: u32,
    /// The index hint of a time-only window.
    index: &'static str,
}

/// Plans the bound query of `filter` and `window`.
fn log_plan(filter: &LogFilter, window: LogWindow) -> LogPlan {
    let mut selection = Selection::new(filter);
    let (order, limit) = match window {
        LogWindow::Newest(limit) => ("DESC", limit),
        LogWindow::After { id, limit } => {
            selection.add("l.id > ?", id);
            ("ASC", limit)
        }
        LogWindow::Before { id, limit } => {
            selection.add("l.id < ?", id);
            ("DESC", limit)
        }
    };
    if selection.predicates.is_empty() {
        selection.predicates.push("l.id > 0".to_owned());
    }
    let prefix = if let Some(text) = &filter.grep {
        selection
            .values
            .insert(0, format!("\"{}\"", text.replace('"', "\"\"")).into());
        selection.predicates.push("(l.id IN (SELECT log FROM hits) OR l.run IN (SELECT run FROM hits) OR l.task IN (SELECT task FROM hits WHERE run IS NULL) OR l.id IN (SELECT d.log FROM daemon_log_rounds d JOIN history_record_rounds h ON h.round=d.round WHERE h.sequence IN (SELECT sequence FROM hits WHERE run IS NULL AND task IS NULL)))".to_owned());
        "WITH hits AS MATERIALIZED (SELECT sequence,log,run,task FROM history_search WHERE history_search MATCH ?) "
    } else {
        ""
    };
    // ORDER BY id can otherwise make SQLite prefer an unindexed scan for time-only windows.
    let index = if (filter.since.is_some() || filter.until.is_some())
        && filter.team.is_none()
        && filter.round.is_none()
        && filter.task.is_none()
        && filter.run.is_none()
        && filter.agent.is_none()
        && filter.level.is_none()
        && filter.event.is_none()
        && filter.supervisor.is_none()
    {
        " INDEXED BY daemon_logs_by_time"
    } else {
        ""
    };
    LogPlan {
        prefix,
        selection,
        order,
        limit,
        index,
    }
}

/// Builds the bound query shared by execution and query-plan verification.
fn log_query(filter: &LogFilter, window: LogWindow) -> (String, Vec<Value>) {
    let mut plan = log_plan(filter, window);
    let sql = format!(
        "{}SELECT l.id,l.first_at,l.at,l.level,l.module,l.event,l.team,l.task,l.run,l.message,l.fields,l.count,l.cut \
             FROM daemon_logs l{} WHERE {} ORDER BY l.id {} LIMIT ?",
        plan.prefix,
        plan.index,
        plan.selection.predicates.join(" AND "),
        plan.order
    );
    plan.selection.values.push(i64::from(plan.limit).into());
    (sql, plan.selection.values)
}

/// Builds the query that sums the estimated bytes of the rows `filter` and `window` select.
fn log_bytes_query(filter: &LogFilter, window: LogWindow) -> (String, Vec<Value>) {
    let mut plan = log_plan(filter, window);
    let sql = format!(
        "{}SELECT COALESCE(SUM(bytes), 0) FROM (SELECT {LOG_ROW_BYTES_SQL} AS bytes \
             FROM daemon_logs l{} WHERE {} ORDER BY l.id {} LIMIT ?)",
        plan.prefix,
        plan.index,
        plan.selection.predicates.join(" AND "),
        plan.order
    );
    plan.selection.values.push(i64::from(plan.limit).into());
    (sql, plan.selection.values)
}

#[cfg(test)]
mod tests;
