//! Reading the rows of `outside_calls`: the query, the window it takes and the row as a reader returns it.

use agent_core::ids::{RunId, TaskId, TeamId};
use agent_core::state::Timestamp;

use super::super::calls::{Outcome, Tool};
use super::super::codec::{time_key, time_key_sql};
use super::super::error::ReadError;
use super::super::reader::Row_;

/// The table the rows are read from; named in the errors of a read.
const TABLE: &str = "outside_calls";

/// The estimated stored bytes of one call row: its text columns plus slack for its numbers.
const CALL_ROW_BYTES_SQL: &str = "256 + octet_length(at) + octet_length(tool) + octet_length(operation) \
    + octet_length(args) + COALESCE(octet_length(dir), 0) + COALESCE(octet_length(team), 0) \
    + COALESCE(octet_length(task), 0) + COALESCE(octet_length(run), 0) + octet_length(outcome) \
    + octet_length(stdout) + octet_length(stderr)";

/// Which part of the table a read takes, in the order of its ids.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallWindow {
    /// The newest `n` rows, returned oldest first.
    Newest(u32),
    /// Every row whose id is greater than `after`, oldest first, at most `limit` of them: the rows a follower has not seen.
    After {
        /// The id of the last row already seen.
        after: i64,
        /// The most rows one read returns.
        limit: u32,
    },
    /// Every matching row, oldest first.
    All,
}

/// The rows a read asks for: the filters are applied together, each only when it is given.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallQuery {
    /// Only the rows of this task.
    pub task: Option<TaskId>,
    /// Only the rows of this run.
    pub run: Option<RunId>,
    /// Only the rows that ended at or after this time.
    pub since: Option<Timestamp>,
    /// Only the rows that ended at or before this time.
    pub until: Option<Timestamp>,
    /// Which of the matching rows are returned.
    pub window: CallWindow,
}

/// One row of `outside_calls` as a reader returns it. The text is what the history stored: already redacted and cut
/// to the `log.call_output_bytes` of its write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallRow {
    /// The row's id in the table; a later row has a greater id.
    pub id: i64,
    /// When the call ended.
    pub at: Timestamp,
    /// The tool that was run: `git`, `agentbus` or `github`.
    pub tool: Tool,
    /// The operation label of the call, as the daemon names it in its logs.
    pub operation: String,
    /// The arguments of the call; for `github`, the method and the path with its query.
    pub args: Vec<String>,
    /// The working directory of the call, when it had one.
    pub dir: Option<String>,
    /// The team the call was made for, when the call was made in one.
    pub team: Option<TeamId>,
    /// The task the call was made for, when the call was made in one.
    pub task: Option<TaskId>,
    /// The run the call was made for, when the call was made in one.
    pub run: Option<RunId>,
    /// How long the call took, in milliseconds.
    pub duration_ms: i64,
    /// The exit code or HTTP status; `None` for a signal or a call that got no answer.
    pub code: Option<i64>,
    /// `ok`, `failed` or `error`.
    pub outcome: Outcome,
    /// The first bytes of the standard output (or the response body), lossy UTF-8.
    pub stdout: String,
    /// The full length of the output in bytes, before the cut.
    pub stdout_bytes: i64,
    /// The first bytes of the standard error (or the request body), lossy UTF-8.
    pub stderr: String,
    /// The full length of the error output in bytes, before the cut.
    pub stderr_bytes: i64,
}

impl CallRow {
    /// The row as one JSON object with every column, the names of the columns as keys. The text is what the history
    /// stored, already cut and redacted.
    #[must_use]
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "id": self.id,
            "at": self.at.to_string(),
            "tool": self.tool.as_str(),
            "operation": self.operation,
            "args": self.args,
            "dir": self.dir,
            "team": self.team,
            "task": self.task,
            "run": self.run,
            "duration_ms": self.duration_ms,
            "code": self.code,
            "outcome": self.outcome.as_str(),
            "stdout": self.stdout,
            "stdout_bytes": self.stdout_bytes,
            "stderr": self.stderr,
            "stderr_bytes": self.stderr_bytes,
        })
    }
}

/// A row as SQLite hands it over, before its typed columns are parsed.
struct RawRow {
    /// The id column.
    id: i64,
    /// The `at` column as stored.
    at: String,
    /// The `tool` column.
    tool: String,
    /// The `operation` column.
    operation: String,
    /// The `args` column, a JSON array of strings.
    args: String,
    /// The `dir` column.
    dir: Option<String>,
    /// The `team` column.
    team: Option<String>,
    /// The `task` column.
    task: Option<String>,
    /// The `run` column.
    run: Option<String>,
    /// The `duration_ms` column.
    duration_ms: i64,
    /// The `code` column.
    code: Option<i64>,
    /// The `outcome` column.
    outcome: String,
    /// The `stdout` column.
    stdout: String,
    /// The `stdout_bytes` column.
    stdout_bytes: i64,
    /// The `stderr` column.
    stderr: String,
    /// The `stderr_bytes` column.
    stderr_bytes: i64,
}

/// Reads the rows of `query` from `snapshot`, in the order its window names.
///
/// # Errors
/// [`ReadError`] when the query fails or a stored value does not parse as its type.
pub(in super::super) fn read_rows(
    snapshot: &rusqlite::Transaction<'_>,
    query: &CallQuery,
) -> Result<Vec<CallRow>, ReadError> {
    read_matching(snapshot, query, None, None)
}

/// Reads the rows of `query` from `snapshot` whose task is one of `tasks`, in the order its window names. No task
/// matches no row.
///
/// # Errors
/// [`ReadError`] when the query fails or a stored value does not parse as its type.
pub(in super::super) fn read_rows_of_tasks(
    snapshot: &rusqlite::Transaction<'_>,
    query: &CallQuery,
    tasks: &[TaskId],
) -> Result<Vec<CallRow>, ReadError> {
    read_matching(snapshot, query, Some(tasks), None)
}

/// Reads the rows of `query` from `snapshot`, within `limit` payload bytes and stopping when `cancelled` is true.
/// The payload bytes of the rows are summed before they are retrieved.
///
/// # Errors
/// [`ReadError`] when the query fails, a stored value does not parse, the payload passes the budget, or the read is
/// cancelled.
pub(in super::super) fn read_rows_within(
    snapshot: &rusqlite::Transaction<'_>,
    query: &CallQuery,
    limit: usize,
    cancelled: &dyn Fn() -> bool,
) -> Result<Vec<CallRow>, ReadError> {
    read_matching(snapshot, query, None, Some(CallBound { limit, cancelled }))
}

/// Reads the rows of `query` from `snapshot` whose task is one of `tasks`, within `limit` payload bytes and stopping
/// when `cancelled` is true. The payload bytes of the rows are summed before they are retrieved.
///
/// # Errors
/// [`ReadError`] when the query fails, a stored value does not parse, the payload passes the budget, or the read is
/// cancelled.
pub(in super::super) fn read_rows_of_tasks_within(
    snapshot: &rusqlite::Transaction<'_>,
    query: &CallQuery,
    tasks: &[TaskId],
    limit: usize,
    cancelled: &dyn Fn() -> bool,
) -> Result<Vec<CallRow>, ReadError> {
    read_matching(snapshot, query, Some(tasks), Some(CallBound { limit, cancelled }))
}

/// The payload byte budget and cancellation probe of a bounded calls read.
#[derive(Clone, Copy)]
struct CallBound<'a> {
    /// The most payload bytes the read may load.
    limit: usize,
    /// Whether the read was cancelled.
    cancelled: &'a dyn Fn() -> bool,
}

/// Reads the rows of `query` from `snapshot`, restricted to `tasks` when it is given, in the order its window names.
///
/// # Errors
/// [`ReadError`] when the query fails or a stored value does not parse as its type; for a bounded read, also when the
/// payload passes the budget or the read is cancelled.
fn read_matching(
    snapshot: &rusqlite::Transaction<'_>,
    query: &CallQuery,
    tasks: Option<&[TaskId]>,
    bound: Option<CallBound<'_>>,
) -> Result<Vec<CallRow>, ReadError> {
    let (after, limit, newest_first) = match query.window {
        CallWindow::Newest(count) => (i64::MIN, i64::from(count), true),
        CallWindow::After { after, limit } => (after, i64::from(limit), false),
        CallWindow::All => (i64::MIN, -1, false),
    };
    let order = if newest_first { "DESC" } else { "ASC" };
    // The task list takes the parameters from ?7 on; `?` placeholders are numbered by hand so that none is reused.
    let task_clause = match tasks {
        None => String::new(),
        Some([]) => "AND 0 ".to_owned(),
        Some(list) => {
            let marks: Vec<String> = (7..7 + list.len()).map(|number| format!("?{number}")).collect();
            format!("AND task IN ({}) ", marks.join(","))
        }
    };
    let filter = format!(
        "WHERE id > ?1 AND (?2 IS NULL OR task = ?2) AND (?3 IS NULL OR run = ?3) \
         AND (?4 IS NULL OR ({since}) >= ?4) AND (?5 IS NULL OR ({until}) <= ?5) {task_clause}",
        since = time_key_sql!("at"),
        until = time_key_sql!("at"),
        task_clause = task_clause
    );
    let mut values: Vec<Box<dyn rusqlite::ToSql>> = vec![
        Box::new(after),
        Box::new(query.task.as_ref().map(|task| task.as_str().to_owned())),
        Box::new(query.run.as_ref().map(|run| run.as_str().to_owned())),
        Box::new(query.since.map(time_key)),
        Box::new(query.until.map(time_key)),
        Box::new(limit),
    ];
    if let Some(list) = tasks {
        for task in list {
            values.push(Box::new(task.as_str().to_owned()));
        }
    }
    if let Some(bound) = bound {
        if (bound.cancelled)() {
            return Err(ReadError::Cancelled);
        }
        let sum_sql = format!(
            "SELECT COALESCE(SUM(bytes), 0) FROM (SELECT {CALL_ROW_BYTES_SQL} AS bytes FROM outside_calls {filter} \
             ORDER BY id {order} LIMIT ?6)"
        );
        let bytes: i64 = snapshot
            .query_row(&sum_sql, rusqlite::params_from_iter(values.iter()), |row| row.get(0))
            .map_err(|source| ReadError::Query { table: TABLE, source })?;
        if usize::try_from(bytes).unwrap_or(usize::MAX) > bound.limit {
            return Err(ReadError::TooLarge { limit: bound.limit });
        }
    }
    let sql = format!(
        "SELECT id, at, tool, operation, args, dir, team, task, run, duration_ms, code, outcome, stdout, \
         stdout_bytes, stderr, stderr_bytes FROM outside_calls {filter}ORDER BY id {order} LIMIT ?6"
    );
    let mut statement = snapshot
        .prepare(&sql)
        .map_err(|source| ReadError::Query { table: TABLE, source })?;
    let mut rows = statement
        .query(rusqlite::params_from_iter(values.iter()))
        .map_err(|source| ReadError::Query { table: TABLE, source })?;
    let mut out = Vec::new();
    let mut used = 0usize;
    while let Some(row) = rows
        .next()
        .map_err(|source| ReadError::Query { table: TABLE, source })?
    {
        if let Some(bound) = bound
            && (bound.cancelled)()
        {
            return Err(ReadError::Cancelled);
        }
        let raw = raw_row(row).map_err(|source| ReadError::Query { table: TABLE, source })?;
        if let Some(bound) = bound {
            used = used.saturating_add(row_bytes(&raw));
            if used > bound.limit {
                return Err(ReadError::TooLarge { limit: bound.limit });
            }
        }
        out.push(parse_row(raw)?);
    }
    if newest_first {
        out.reverse();
    }
    Ok(out)
}

/// One raw row of the select of [`read_matching`].
fn raw_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<RawRow> {
    Ok(RawRow {
        id: row.get(0)?,
        at: row.get(1)?,
        tool: row.get(2)?,
        operation: row.get(3)?,
        args: row.get(4)?,
        dir: row.get(5)?,
        team: row.get(6)?,
        task: row.get(7)?,
        run: row.get(8)?,
        duration_ms: row.get(9)?,
        code: row.get(10)?,
        outcome: row.get(11)?,
        stdout: row.get(12)?,
        stdout_bytes: row.get(13)?,
        stderr: row.get(14)?,
        stderr_bytes: row.get(15)?,
    })
}

/// The estimated stored bytes of one raw call row, matching [`CALL_ROW_BYTES_SQL`].
fn row_bytes(raw: &RawRow) -> usize {
    256 + raw.at.len()
        + raw.tool.len()
        + raw.operation.len()
        + raw.args.len()
        + raw.dir.as_ref().map_or(0, String::len)
        + raw.team.as_ref().map_or(0, String::len)
        + raw.task.as_ref().map_or(0, String::len)
        + raw.run.as_ref().map_or(0, String::len)
        + raw.outcome.len()
        + raw.stdout.len()
        + raw.stderr.len()
}

/// Parses the typed columns of one stored row.
///
/// # Errors
/// [`ReadError::Value`] when a column does not parse as its type.
fn parse_row(raw: RawRow) -> Result<CallRow, ReadError> {
    let here = Row_::of(TABLE, raw.id.to_string());
    Ok(CallRow {
        id: raw.id,
        at: here.value("at", raw.at.parse::<Timestamp>())?,
        tool: here.value("tool", raw.tool.parse::<Tool>())?,
        operation: raw.operation,
        args: here.value("args", serde_json::from_str(&raw.args))?,
        dir: raw.dir,
        team: raw.team.map(|text| here.value("team", text.parse())).transpose()?,
        task: raw.task.map(|text| here.value("task", text.parse())).transpose()?,
        run: raw.run.map(|text| here.value("run", text.parse())).transpose()?,
        duration_ms: raw.duration_ms,
        code: raw.code,
        outcome: here.value("outcome", raw.outcome.parse::<Outcome>())?,
        stdout: raw.stdout,
        stdout_bytes: raw.stdout_bytes,
        stderr: raw.stderr,
        stderr_bytes: raw.stderr_bytes,
    })
}
