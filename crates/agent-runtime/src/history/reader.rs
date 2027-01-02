//! The reading API of the history: typed answers to the questions about a team, a round and a run.
//!
//! A reader opens the file read-only and needs no daemon. Every row is read through the checks of the types (an ID is an
//! ID, a status is a status) and the rules of its record, so a file that was changed by something else is refused with
//! the row named, not half believed. Each answer is read in one transaction: it is a whole snapshot, never a record the
//! writer was in the middle of.

use std::cell::Cell;
use std::collections::{BTreeMap, HashMap};
use std::num::{NonZeroU32, NonZeroU64, NonZeroUsize};
use std::path::Path;
use std::str::FromStr;
use std::time::Duration;

use agent_core::cli::{ActivityEvent, CallOutcome, CallResult};
use agent_core::config::{AbsolutePath, EnvName, ModelName, TailscaleLogin};
use agent_core::decide::checks::{Change, FileChange, Lines};
use agent_core::decide::worker_time::RunSpan;
use agent_core::history::{
    AgentIdentity, ChangeKind, ClientKind, CommitRecord, Cut, EndKind, HowChosen, ItemText, Launch, PlanEntry,
    RoundOpening, RoundSubject, RunChanges, RunEndRecord, RunSession, RunStart, RunWhy, SequencedRecord,
    SnapshotRecord, Step, StepKind, TeamStart, WhyKind,
};
use agent_core::ids::{AgentName, BranchName, ItemId, RoundId, RunId, TaskId, TeamId};
use agent_core::kinds::{CliKind, Role, Tier};
use agent_core::log::{InvalidLogEntry, LogEntry, LogEntryParts, LogEvent, LogLevel};
use agent_core::protocol::{Client, ControlAction};
use agent_core::repo_path::RepoPath;
use agent_core::snapshot_prune::SnapshotPrune;
use agent_core::state::{CommitId, MergeMode, PrNumber, RunEnd, SessionId, StopCause, Timestamp};
use agent_core::status::RunOutcome;
use rusqlite::{Connection, OpenFlags, OptionalExtension, Row, Transaction, params};

mod profile;
pub(super) mod query;
mod reminders;
pub(super) mod room_context;
mod run_facts;
mod sequenced;
mod stats;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod span_tests;

#[cfg(test)]
mod worker_quality_tests;

use super::codec::{parse_time, time_key, time_key_sql};
use super::error::{ReadError, ValueProblem};
use super::judgements::JudgementRecord;
use super::migrate::{latest, version_of};
use super::plans::PlanRecord;
use super::schema::{DAEMON_LOGS_VERSION, MIGRATIONS, SNAPSHOT_PRUNES_VERSION, SNAPSHOTS_VERSION, STOP_CAUSES_VERSION};
use super::usage::{has_table, read_count};

/// How long a reader waits for the lock of a database that is being checkpointed.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// SQL expression estimating the encoded metadata bytes of a run aliased `r`, with slack for fields counted separately.
const RUN_METADATA_BYTES_SQL: &str = "\
    octet_length(json_quote(r.prompt)) + octet_length(r.worktree) + octet_length(r.branch) \
    + COALESCE(octet_length(r.session), 0) + octet_length(r.cut) \
    + COALESCE((SELECT SUM(COALESCE(octet_length(round), 0) + 64) FROM run_rounds rr WHERE rr.run = r.run), 0) \
    + COALESCE((SELECT octet_length(json_quote(l.args)) + octet_length(json_quote(l.env_names)) \
    + octet_length(l.working_dir) + octet_length(l.program) + octet_length(l.cut) \
    FROM launches l WHERE l.run = r.run), 0) + COALESCE((SELECT octet_length(json_quote(e.final_message)) \
    + octet_length(e.cut) FROM run_ends e WHERE e.run = r.run), 0) + 2048";
/// The most runs one bounded runs read may load.
const MAX_RUNS_READ: NonZeroUsize = NonZeroUsize::new(10_000).unwrap();

/// The least severe level a page of the daemon log shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MinLevel {
    /// `warn` and `error`.
    Warn,
    /// `info`, `warn` and `error`.
    Info,
    /// Every level, `debug` included.
    All,
}

/// An ended worker request try, as recorded in the daemon log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerRequestOutcome {
    /// Worker that performed the try.
    pub worker: String,
    /// Request whose try ended.
    pub request: String,
    /// Outcome of the try, including neutral conflicts and interruptions.
    pub outcome: String,
}

/// What a page of the daemon log is cut by; see [`Reader::daemon_logs_page`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogPageQuery {
    /// Only entries with an ID below this one: the page after the one whose smallest ID it is; `None` starts at the
    /// newest entry.
    pub before: Option<i64>,
    /// The least severe level shown.
    pub min_level: MinLevel,
    /// A text the message, event, module, team or task must contain, matched literally and without regard to the case
    /// of ASCII letters; `None` shows every entry.
    pub text: Option<String>,
    /// The most entries returned.
    pub limit: u32,
}

/// A record as the database keeps it, with the names of the fields whose text was cut.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stored<T> {
    /// The record.
    pub value: T,
    /// The fields that were cut at the limit of text.
    pub cut: Cut,
}

/// What a checkpoint of a round keeps of a worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoundCheckpoint {
    /// The task whose worktree the checkpoint keeps.
    pub task: TaskId,
    /// The tip of the worktree's branch; `None` when git could not say.
    pub head: Option<agent_core::state::CommitId>,
    /// The reference of the snapshot; `None` when it could not be taken.
    pub snapshot: Option<String>,
    /// The pull request of the round at the checkpoint, when there was one.
    pub pull_request: Option<agent_core::state::PrNumber>,
    /// Whether that pull request was a draft.
    pub draft: bool,
}

/// The newest checkpoint of a round for a holder, with what it says of the work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LastCheckpoint {
    /// When it was taken.
    pub at: agent_core::state::Timestamp,
    /// The task whose worktree the checkpoint keeps.
    pub task: TaskId,
    /// The kind of work it keeps.
    pub job: agent_core::history::CheckpointJob,
    /// The tier of the holder.
    pub tier: agent_core::kinds::Tier,
    /// The pull request of the round or of the review at the checkpoint, when there was one.
    pub pull_request: Option<agent_core::state::PrNumber>,
    /// The review pass at the checkpoint, when it was taken.
    pub review_pass: Option<u32>,
    /// The step it was taken after.
    pub cause: agent_core::history::CheckpointCause,
    /// The tip of the worktree's branch; `None` when git could not say.
    pub head: Option<agent_core::state::CommitId>,
    /// The reference of the snapshot; `None` when it could not be taken.
    pub snapshot: Option<String>,
    /// What is meant, done and left; `None` for a checkpoint that kept no account of the work.
    pub content: Option<agent_core::history::CheckpointContent>,
}

/// The newest tool call of a run and the step right after it.
#[derive(Debug, Clone, PartialEq)]
pub struct LastToolCall {
    /// The tool call: a command, a file edit, a call of an agentbus tool or of another tool.
    pub call: Stored<Step>,
    /// The step right after the call; `None` while nothing has followed it.
    pub next: Option<Stored<Step>>,
}

/// The newest runs of a task and whether older ones were left out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewestRuns {
    /// The newest runs, oldest first.
    pub runs: Vec<RunRow>,
    /// Whether the task has runs older than those in [`NewestRuns::runs`].
    pub left_out: bool,
}

/// A run with what was recorded about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunRow {
    /// How it started.
    pub start: Stored<RunStart>,
    /// How its process started; absent when the run failed before it had one.
    pub launch: Option<Stored<Launch>>,
    /// How it ended; absent while it is going, and for a run the daemon did not see end.
    pub end: Option<Stored<RunEndRecord>>,
    /// Why the harness stopped this run; absent for older history and human stops.
    pub stop_cause: Option<agent_core::state::StopCause>,
}

impl RunRow {
    /// The role, start and end of this run, for the worker time of a round; the end is absent while it is going.
    #[must_use]
    pub fn span(&self) -> RunSpan {
        RunSpan {
            role: self.start.value.role,
            start: self.start.value.at,
            end: self.end.as_ref().map(|end| end.value.at),
        }
    }
}

/// The prompt of one run of a round.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoundPrompt {
    /// The run.
    pub run: RunId,
    /// When it started.
    pub at: Timestamp,
    /// The agent.
    pub agent: String,
    /// Its role.
    pub role: Role,
    /// The prompt, whole unless the record says it was cut.
    pub prompt: String,
    /// Whether the prompt was cut.
    pub was_cut: bool,
}

/// A run started in a time range, with the prompt it was started with, as [`Reader::prompts_between`] returns it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptRow {
    /// The run.
    pub run: RunId,
    /// When it started.
    pub at: Timestamp,
    /// Its role.
    pub role: Role,
    /// The CLI kind it ran with.
    pub cli: CliKind,
    /// The prompt as the history holds it.
    pub prompt: String,
}

/// A run with its start and its usage, as [`Reader::run_usages_between`] returns it: the run, when it started, its role,
/// its CLI kind and what its stream told of its usage.
pub type RunUsageRow = (RunId, Timestamp, Role, CliKind, agent_core::cli::RunUsage);

/// An ended run's profile facts and the identity and dimensions used by read-only views.
#[derive(Debug, Clone, PartialEq)]
pub struct RunFactRow {
    /// Stable run identifier, including when two runs have identical facts.
    pub run: RunId,
    /// Start timestamp used for half-open time ranges and local days.
    pub at: Timestamp,
    /// CLI recorded when the run started, independent of current configuration.
    pub cli: CliKind,
    /// Usage, termination and tool-call facts for this ended run.
    pub fact: agent_core::model_profile::RunFact,
}

/// The shared byte budget and cancellation probe of a bounded history read.
#[derive(Clone, Copy)]
struct Bound<'a> {
    /// Bytes charged so far by every load of this read.
    used: &'a Cell<usize>,
    /// The most bytes the read may charge.
    limit: usize,
    /// Returns true when the caller cancelled the read.
    probe: &'a dyn Fn() -> bool,
}

/// The byte budget and cancellation probe of a bounded history read; `None` when unbounded.
type Limit<'a> = Option<Bound<'a>>;

/// Refuses `bytes` more of a bounded read when it would pass the budget or the read is cancelled.
fn check_fit(bound: Limit<'_>, bytes: usize) -> Result<(), ReadError> {
    let Some(bound) = bound else { return Ok(()) };
    if (bound.probe)() {
        return Err(ReadError::Cancelled);
    }
    if bound.used.get().saturating_add(bytes) > bound.limit {
        return Err(ReadError::TooLarge { limit: bound.limit });
    }
    Ok(())
}

/// Charges `bytes` to the shared budget of a bounded read, refusing cancellation or a pass of the budget.
fn take(bound: Limit<'_>, bytes: usize) -> Result<(), ReadError> {
    check_fit(bound, bytes)?;
    if let Some(bound) = bound {
        bound.used.set(bound.used.get().saturating_add(bytes));
    }
    Ok(())
}

/// Refuses a bounded read before it retrieves the text fields `sql` measures for `arguments`.
fn check_sql(
    snapshot: &Transaction<'_>,
    table: &'static str,
    sql: &str,
    arguments: impl rusqlite::Params,
    bound: Limit<'_>,
) -> Result<(), ReadError> {
    let Some(bound) = bound else { return Ok(()) };
    if (bound.probe)() {
        return Err(ReadError::Cancelled);
    }
    let bytes: i64 = snapshot
        .query_row(sql, arguments, |row| row.get(0))
        .map_err(query(table))?;
    let bytes = match usize::try_from(bytes) {
        Ok(bytes) => bytes,
        // A SQL length is not negative; one that does not fit a usize passes every budget.
        Err(_) => usize::MAX,
    };
    if bound.used.get().saturating_add(bytes) > bound.limit {
        return Err(ReadError::TooLarge { limit: bound.limit });
    }
    Ok(())
}

/// The history database, open read-only.
#[derive(Debug)]
pub struct Reader {
    /// The connection.
    connection: Connection,
}

/// Which row is being read, for the error of a value that is not valid.
pub(super) struct Row_ {
    /// The table.
    table: &'static str,
    /// The key of the row, as text.
    key: String,
}

impl Row_ {
    /// A row of `table` with the key `key`.
    pub(super) fn of(table: &'static str, key: impl Into<String>) -> Self {
        Self { table, key: key.into() }
    }

    /// The value a column holds, or the error that names this row and `column`.
    pub(super) fn value<T, E>(&self, column: &'static str, parsed: Result<T, E>) -> Result<T, ReadError>
    where
        ValueProblem: From<E>,
    {
        parsed.map_err(|source| self.problem(column, ValueProblem::from(source)))
    }

    /// The error of a column of this row.
    pub(super) fn problem(&self, column: &'static str, source: ValueProblem) -> ReadError {
        ReadError::Value {
            table: self.table,
            column,
            key: self.key.clone(),
            source,
        }
    }

    /// The error of a rule of this row's record that `column` breaks.
    pub(super) fn rule(&self, column: &'static str, rule: &'static str) -> ReadError {
        self.problem(column, ValueProblem::Rule { rule })
    }

    /// The text of an optional column that the record needs.
    fn needed<'a>(&self, column: &'static str, value: Option<&'a str>) -> Result<&'a str, ReadError> {
        value.ok_or_else(|| self.rule(column, "the kind of this row needs this column"))
    }

    /// Checks that a column the record does not use is empty.
    fn absent<T>(&self, column: &'static str, value: Option<&T>) -> Result<(), ReadError> {
        if value.is_some() {
            return Err(self.rule(column, "the kind of this row does not use this column"));
        }
        Ok(())
    }

    /// The fields cut, from the `cut` column.
    fn cut(&self, text: &str, known: &[&'static str]) -> Result<Cut, ReadError> {
        self.value("cut", Cut::parse(text, known))
    }
}

/// The error of a query of `table`.
fn query(table: &'static str) -> impl Fn(rusqlite::Error) -> ReadError {
    move |source| ReadError::Query { table, source }
}

/// The statement and the values of one page of the daemon log. Only fixed fragments enter the SQL text; every value
/// the caller chose is bound.
fn page_sql(wanted: &LogPageQuery) -> (String, Vec<rusqlite::types::Value>) {
    use rusqlite::types::Value;
    let mut predicates = vec![
        match wanted.min_level {
            MinLevel::Warn => "level IN ('warn', 'error')",
            MinLevel::Info => "level IN ('info', 'warn', 'error')",
            MinLevel::All => "level IN ('debug', 'info', 'warn', 'error')",
        }
        .to_owned(),
    ];
    let mut values = Vec::new();
    if let Some(before) = wanted.before {
        values.push(Value::Integer(before));
        predicates.push(format!("id < ?{}", values.len()));
    }
    if let Some(text) = &wanted.text {
        values.push(Value::Text(like_pattern(text)));
        let n = values.len();
        let columns = ["message", "event", "module", "team", "task"];
        let any = columns
            .iter()
            .map(|column| format!("{column} LIKE ?{n} ESCAPE '\\'"))
            .collect::<Vec<_>>()
            .join(" OR ");
        predicates.push(format!("({any})"));
    }
    values.push(Value::Integer(i64::from(wanted.limit)));
    let sql = format!(
        "SELECT id, first_at, at, level, module, event, team, task, run, message, fields, count, cut \
         FROM daemon_logs WHERE {} ORDER BY id DESC LIMIT ?{}",
        predicates.join(" AND "),
        values.len()
    );
    (sql, values)
}

/// The `LIKE` pattern that matches `text` anywhere, with `%`, `_` and `\` standing for themselves.
fn like_pattern(text: &str) -> String {
    let mut pattern = String::with_capacity(text.len() + 2);
    pattern.push('%');
    for character in text.chars() {
        if matches!(character, '%' | '_' | '\\') {
            pattern.push('\\');
        }
        pattern.push(character);
    }
    pattern.push('%');
    pattern
}

/// A count as the `u32` a record holds.
fn count(row: &Row_, column: &'static str, value: i64) -> Result<u32, ReadError> {
    row.value(column, u32::try_from(value))
}

impl Reader {
    /// Sessions reported by `run`, in observation order; version 1 histories have none.
    ///
    /// # Errors
    /// [`ReadError`] if a row or database cannot be read.
    pub fn sessions(&self, run: &RunId) -> Result<Vec<RunSession>, ReadError> {
        let table = "run_sessions";
        let snapshot = self.snapshot(table)?;
        if version_of(&snapshot).map_err(query(table))? < 2 {
            return Ok(Vec::new());
        }
        let mut statement = snapshot
            .prepare("SELECT n, at, session FROM run_sessions WHERE run = ?1 ORDER BY n")
            .map_err(query(table))?;
        let mut rows = statement.query(params![run.as_str()]).map_err(query(table))?;
        let mut sessions = Vec::new();
        while let Some(row) = rows.next().map_err(query(table))? {
            let n: i64 = row.get(0).map_err(query(table))?;
            let here = Row_::of(table, format!("{run}/{n}"));
            let number = NonZeroU32::new(count(&here, "n", n)?)
                .ok_or_else(|| here.rule("n", "a session number starts at one"))?;
            sessions.push(RunSession {
                run: run.clone(),
                number,
                at: here.value("at", parse_time(&row.get::<_, String>(1).map_err(query(table))?))?,
                session: here.value(
                    "session",
                    SessionId::from_str(&row.get::<_, String>(2).map_err(query(table))?),
                )?,
            });
        }
        Ok(sessions)
    }

    /// Opens the history at `path` for reading.
    ///
    /// # Errors
    /// [`ReadError::Open`] when the file cannot be opened; [`ReadError::Empty`] when no daemon has written to it;
    /// [`ReadError::Newer`] when it is of a version this build does not know.
    pub fn open(path: &Path) -> Result<Self, ReadError> {
        let open = |source| ReadError::Open {
            path: path.to_path_buf(),
            source,
        };
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let connection = Connection::open_with_flags(path, flags).map_err(open)?;
        connection.busy_timeout(BUSY_TIMEOUT).map_err(open)?;
        let found = version_of(&connection).map_err(open)?;
        let supported = latest(MIGRATIONS);
        if found == 0 {
            return Err(ReadError::Empty {
                path: path.to_path_buf(),
            });
        }
        if found > supported {
            return Err(ReadError::Newer {
                path: path.to_path_buf(),
                found,
                supported,
            });
        }
        sequenced::prepare(&connection, found).map_err(query("history_records"))?;
        Ok(Self { connection })
    }

    /// An interrupt that stops the query this reader is running, for a caller that cancels its history read.
    pub fn interrupt_handle(&self) -> impl Fn() + Send + Sync + 'static {
        let handle = self.connection.get_interrupt_handle();
        move || handle.interrupt()
    }
    /// A snapshot of the database to read one answer from.
    fn snapshot(&self, table: &'static str) -> Result<Transaction<'_>, ReadError> {
        self.connection.unchecked_transaction().map_err(query(table))
    }

    /// The schema as `docs/history.schema.sql` pins it: `PRAGMA user_version` and what `sqlite_master` holds.
    ///
    /// # Errors
    /// [`ReadError::Query`].
    pub fn schema(&self) -> Result<String, ReadError> {
        let table = "sqlite_master";
        let snapshot = self.snapshot(table)?;
        let version = version_of(&snapshot).map_err(query(table))?;
        let mut statement = snapshot
            .prepare("SELECT sql FROM sqlite_master WHERE sql IS NOT NULL ORDER BY rowid")
            .map_err(query(table))?;
        let objects: Vec<String> = statement
            .query_map([], |row| row.get(0))
            .map_err(query(table))?
            .collect::<Result<_, _>>()
            .map_err(query(table))?;
        let mut text = format!("PRAGMA user_version = {version};\n\n");
        for object in objects {
            text.push_str(&object);
            text.push_str(";\n\n");
        }
        Ok(text)
    }

    /// The team `team`, as it started.
    ///
    /// # Errors
    /// [`ReadError`].
    pub fn team(&self, team: &TeamId) -> Result<Option<Stored<TeamStart>>, ReadError> {
        let snapshot = self.snapshot("teams")?;
        read_team(&snapshot, team, None)
    }

    /// Every team of the history, oldest first.
    ///
    /// # Errors
    /// [`ReadError`].
    pub fn teams(&self) -> Result<Vec<Stored<TeamStart>>, ReadError> {
        let snapshot = self.snapshot("teams")?;
        let mut statement = snapshot
            .prepare("SELECT team FROM teams ORDER BY at, rowid")
            .map_err(query("teams"))?;
        let ids: Vec<String> = statement
            .query_map([], |row| row.get(0))
            .map_err(query("teams"))?
            .collect::<Result<_, _>>()
            .map_err(query("teams"))?;
        drop(statement);
        let mut teams = Vec::with_capacity(ids.len());
        for id in ids {
            let team = Row_::of("teams", &id).value("team", TeamId::from_str(&id))?;
            if let Some(team) = read_team(&snapshot, &team, None)? {
                teams.push(team);
            }
        }
        Ok(teams)
    }

    /// Every entry of `daemon_logs`, in write order (`id ASC`); databases before version 4 have none.
    ///
    /// # Errors
    /// [`ReadError`] if a row or the database cannot be read.
    pub fn daemon_logs(&self) -> Result<Vec<LogEntry>, ReadError> {
        let snapshot = self.snapshot("daemon_logs")?;
        read_daemon_logs(
            &snapshot,
            "SELECT id, first_at, at, level, module, event, team, task, run, message, fields, count, cut \
             FROM daemon_logs ORDER BY id ASC",
            None,
        )
    }

    /// One page of `daemon_logs`, newest first (`id DESC`), cut in SQL by `wanted`: it never reads the rows it does not
    /// return. Databases before version 4 have no log and give an empty list.
    ///
    /// # Errors
    /// [`ReadError`] if a row or the database cannot be read.
    pub fn daemon_logs_page(&self, wanted: &LogPageQuery) -> Result<Vec<LogEntry>, ReadError> {
        let table = "daemon_logs";
        let snapshot = self.snapshot(table)?;
        if version_of(&snapshot).map_err(query(table))? < DAEMON_LOGS_VERSION {
            return Ok(Vec::new());
        }
        let (sql, values) = page_sql(wanted);
        let mut statement = snapshot.prepare(&sql).map_err(query(table))?;
        let mut rows = statement
            .query(rusqlite::params_from_iter(values))
            .map_err(query(table))?;
        let mut entries = Vec::new();
        while let Some(row) = rows.next().map_err(query(table))? {
            entries.push(decode_daemon_log(&snapshot, row)?);
        }
        Ok(entries)
    }

    /// The newest `newest` worker-request endings, returned oldest first; incomplete rows are skipped.
    /// Databases before the daemon-log schema return an empty list. No data or schema is changed.
    ///
    /// # Errors
    /// [`ReadError::Query`] if the snapshot, query, limit or a row cannot be read.
    pub fn worker_request_outcomes(&self, newest: usize) -> Result<Vec<WorkerRequestOutcome>, ReadError> {
        let table = "daemon_logs";
        let snapshot = self.snapshot(table)?;
        if version_of(&snapshot).map_err(query(table))? < DAEMON_LOGS_VERSION {
            return Ok(Vec::new());
        }
        let mut statement = snapshot
            .prepare(
                "SELECT id, json_extract(fields, '$.worker'), json_extract(fields, '$.request'), \
             json_extract(fields, '$.outcome') FROM daemon_logs \
             WHERE event = 'worker_request_ended' ORDER BY id DESC LIMIT ?1",
            )
            .map_err(query(table))?;
        let limit = i64::try_from(newest)
            .map_err(|source| query(table)(rusqlite::Error::ToSqlConversionFailure(Box::new(source))))?;
        let mut rows = statement.query(params![limit]).map_err(query(table))?;
        let mut outcomes = Vec::new();
        while let Some(row) = rows.next().map_err(query(table))? {
            let worker: Option<String> = row.get(1).map_err(query(table))?;
            let request: Option<String> = row.get(2).map_err(query(table))?;
            let outcome: Option<String> = row.get(3).map_err(query(table))?;
            if let (Some(worker), Some(request), Some(outcome)) = (worker, request, outcome) {
                outcomes.push(WorkerRequestOutcome {
                    worker,
                    request,
                    outcome,
                });
            }
        }
        outcomes.reverse();
        Ok(outcomes)
    }

    /// The entries of `daemon_logs` for `team`, in write order (`id ASC`).
    ///
    /// # Errors
    /// [`ReadError`] if a row or the database cannot be read.
    pub fn daemon_logs_for_team(&self, team: &TeamId) -> Result<Vec<LogEntry>, ReadError> {
        let snapshot = self.snapshot("daemon_logs")?;
        read_daemon_logs(
            &snapshot,
            "SELECT id, first_at, at, level, module, event, team, task, run, message, fields, count, cut \
             FROM daemon_logs WHERE team = ?1 ORDER BY id ASC",
            Some(team.as_str()),
        )
    }

    /// The entries of `daemon_logs` linked to `round`, in write order (`id ASC`).
    ///
    /// # Errors
    /// [`ReadError`] if a row or the database cannot be read.
    pub fn daemon_logs_for_round(&self, round: &RoundId) -> Result<Vec<LogEntry>, ReadError> {
        let snapshot = self.snapshot("daemon_logs")?;
        read_daemon_logs(
            &snapshot,
            "SELECT l.id, l.first_at, l.at, l.level, l.module, l.event, l.team, l.task, l.run, \
                    l.message, l.fields, l.count, l.cut \
             FROM daemon_log_rounds AS r \
             JOIN daemon_logs AS l ON l.id = r.log \
             WHERE r.round = ?1 ORDER BY l.id ASC",
            Some(round.as_str()),
        )
    }

    /// The entries of `daemon_logs` for `task`, in write order (`id ASC`).
    ///
    /// # Errors
    /// [`ReadError`] if a row or the database cannot be read.
    pub fn daemon_logs_for_task(&self, task: &TaskId) -> Result<Vec<LogEntry>, ReadError> {
        let snapshot = self.snapshot("daemon_logs")?;
        read_daemon_logs(
            &snapshot,
            "SELECT id, first_at, at, level, module, event, team, task, run, message, fields, count, cut \
             FROM daemon_logs WHERE task = ?1 ORDER BY id ASC",
            Some(task.as_str()),
        )
    }

    /// The entries of `daemon_logs` for `run`, in write order (`id ASC`).
    ///
    /// # Errors
    /// [`ReadError`] if a row or the database cannot be read.
    pub fn daemon_logs_for_run(&self, run: &RunId) -> Result<Vec<LogEntry>, ReadError> {
        let snapshot = self.snapshot("daemon_logs")?;
        read_daemon_logs(
            &snapshot,
            "SELECT id, first_at, at, level, module, event, team, task, run, message, fields, count, cut \
             FROM daemon_logs WHERE run = ?1 ORDER BY id ASC",
            Some(run.as_str()),
        )
    }

    /// The rounds of `team`, oldest first.
    ///
    /// # Errors
    /// [`ReadError`].
    pub fn rounds_of_team(&self, team: &TeamId) -> Result<Vec<Stored<RoundOpening>>, ReadError> {
        let snapshot = self.snapshot("rounds")?;
        let ids = keys(
            &snapshot,
            "rounds",
            "SELECT round FROM rounds WHERE team = ?1 ORDER BY at, rowid",
            team.as_str(),
        )?;
        let mut rounds = Vec::with_capacity(ids.len());
        for id in ids {
            let round = RoundId::from_str(&id)
                .map_err(|source| Row_::of("rounds", id.clone()).problem("round", ValueProblem::from(source)))?;
            rounds.extend(read_round(&snapshot, &round, None)?);
        }
        Ok(rounds)
    }

    /// The round `round`, as it opened.
    ///
    /// # Errors
    /// [`ReadError`].
    pub fn round(&self, round: &RoundId) -> Result<Option<Stored<RoundOpening>>, ReadError> {
        let snapshot = self.snapshot("rounds")?;
        read_round(&snapshot, round, None)
    }

    /// When the round `round` was closed, or `None` while it is open: the time of its last `round_closed` record.
    ///
    /// # Errors
    /// [`ReadError`] when the history cannot be read or the stored time does not parse.
    pub fn round_closed_at(&self, round: &RoundId) -> Result<Option<Timestamp>, ReadError> {
        let snapshot = self.snapshot("history_records")?;
        read_round_closed(&snapshot, round)
    }

    /// The rows of `outside_calls` that `query` asks for, in id order.
    ///
    /// # Errors
    /// [`ReadError`] if the query fails or a stored value does not parse as its type.
    pub fn outside_calls(&self, query: &super::calls::CallQuery) -> Result<Vec<super::calls::CallRow>, ReadError> {
        let snapshot = self.snapshot("outside_calls")?;
        super::calls::read_rows(&snapshot, query)
    }

    /// The rows of `outside_calls` that `query` asks for whose task is one of `tasks`, in the order of its window. No
    /// task in `tasks` matches no row. The query's own task filter applies as well.
    ///
    /// # Errors
    /// [`ReadError`].
    pub fn outside_calls_of_tasks(
        &self,
        tasks: &[TaskId],
        query: &super::calls::CallQuery,
    ) -> Result<Vec<super::calls::CallRow>, ReadError> {
        let snapshot = self.snapshot("outside_calls")?;
        super::calls::read_rows_of_tasks(&snapshot, query, tasks)
    }

    /// The rows of `outside_calls` that `query` asks for, refused when their payload passes `limit` bytes or
    /// `cancelled` is true.
    ///
    /// # Errors
    /// [`ReadError`] when the query fails, a stored value does not parse, the payload passes the budget, or the read is
    /// cancelled.
    pub fn outside_calls_within(
        &self,
        query: &super::calls::CallQuery,
        limit: usize,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Vec<super::calls::CallRow>, ReadError> {
        let snapshot = self.snapshot("outside_calls")?;
        super::calls::read_rows_within(&snapshot, query, limit, cancelled)
    }

    /// The rows of `outside_calls` of `tasks` that `query` asks for, refused when their payload passes `limit` bytes or
    /// `cancelled` is true.
    ///
    /// # Errors
    /// [`ReadError`] when the query fails, a stored value does not parse, the payload passes the budget, or the read is
    /// cancelled.
    pub fn outside_calls_of_tasks_within(
        &self,
        tasks: &[TaskId],
        query: &super::calls::CallQuery,
        limit: usize,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Vec<super::calls::CallRow>, ReadError> {
        let snapshot = self.snapshot("outside_calls")?;
        super::calls::read_rows_of_tasks_within(&snapshot, query, tasks, limit, cancelled)
    }

    /// The runs selected by `filter`, oldest first, refused when their metadata passes `limit` bytes or `cancelled`
    /// is true.
    ///
    /// # Errors
    /// [`ReadError`] when the history cannot be read or the bounded read stops early.
    pub fn runs_within(
        &self,
        filter: &query::LogFilter,
        limit: usize,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Vec<RunRow>, ReadError> {
        if cancelled() {
            return Err(ReadError::Cancelled);
        }
        let snapshot = self.snapshot("runs")?;
        let (ids, next) = covered_rows(
            &snapshot,
            filter,
            None,
            MAX_RUNS_READ,
            limit,
            FirstRun::Refused,
            Some(cancelled),
        )?;
        if next.is_some() {
            return Err(ReadError::TooLarge { limit });
        }
        read_runs_within(&snapshot, &ids, limit, cancelled)
    }

    /// The runs of `team`, oldest first.
    ///
    /// # Errors
    /// [`ReadError`].
    pub fn runs_of_team(&self, team: &TeamId) -> Result<Vec<RunRow>, ReadError> {
        let snapshot = self.snapshot("runs")?;
        let ids = keys(
            &snapshot,
            "runs",
            "SELECT run FROM runs WHERE team = ?1 ORDER BY at, rowid",
            team.as_str(),
        )?;
        read_runs(&snapshot, &ids)
    }

    /// The runs of `team` that have no end yet, oldest first. Only these runs are read in full, so the read stays
    /// small however long the team has run.
    ///
    /// # Errors
    /// [`ReadError`].
    pub fn running_runs_of_team(&self, team: &TeamId) -> Result<Vec<RunRow>, ReadError> {
        let snapshot = self.snapshot("runs")?;
        let ids = keys(
            &snapshot,
            "runs",
            "SELECT run FROM runs WHERE team = ?1 AND run NOT IN (SELECT run FROM run_ends) ORDER BY at, rowid",
            team.as_str(),
        )?;
        read_runs(&snapshot, &ids)
    }

    /// The newest tool call of `run` and the step right after it, read without decoding the other steps.
    ///
    /// # Errors
    /// [`ReadError`].
    pub fn last_tool_call(&self, run: &RunId) -> Result<Option<LastToolCall>, ReadError> {
        let snapshot = self.snapshot("steps")?;
        let Some(call) = read_newest_tool_call(&snapshot, run)? else {
            return Ok(None);
        };
        let next = read_step_after(&snapshot, run, call.value.number.get())?;
        Ok(Some(LastToolCall { call, next }))
    }

    /// The runs that worked for `round`, oldest first.
    ///
    /// # Errors
    /// [`ReadError`].
    pub fn runs_of_round(&self, round: &RoundId) -> Result<Vec<RunRow>, ReadError> {
        let snapshot = self.snapshot("runs")?;
        let ids = keys(
            &snapshot,
            "run_rounds",
            "SELECT runs.run FROM run_rounds JOIN runs ON runs.run = run_rounds.run WHERE run_rounds.round = ?1 \
             ORDER BY runs.at, runs.rowid",
            round.as_str(),
        )?;
        read_runs(&snapshot, &ids)
    }

    /// The runs of `task`, oldest first.
    ///
    /// # Errors
    /// [`ReadError`].
    pub fn runs_of_task(&self, task: &TaskId) -> Result<Vec<RunRow>, ReadError> {
        let snapshot = self.snapshot("runs")?;
        let ids = keys(
            &snapshot,
            "runs",
            "SELECT run FROM runs WHERE task = ?1 ORDER BY at, rowid",
            task.as_str(),
        )?;
        read_runs(&snapshot, &ids)
    }

    /// The newest `limit` runs of `task`, oldest first, read without decoding the older ones.
    ///
    /// # Errors
    /// [`ReadError`].
    pub fn newest_runs_of_task(&self, task: &TaskId, limit: NonZeroUsize) -> Result<NewestRuns, ReadError> {
        let snapshot = self.snapshot("runs")?;
        // One more than the limit tells whether older runs exist; only the keys of the rows are read for it.
        let wanted = limit.get().saturating_add(1);
        let mut ids = keys(
            &snapshot,
            "runs",
            &format!("SELECT run FROM runs WHERE task = ?1 ORDER BY at DESC, rowid DESC LIMIT {wanted}"),
            task.as_str(),
        )?;
        let left_out = ids.len() > limit.get();
        ids.truncate(limit.get());
        ids.reverse();
        Ok(NewestRuns {
            runs: read_runs(&snapshot, &ids)?,
            left_out,
        })
    }

    /// The run records of `task`, newest first: the newest `limit` of those written before the sequence `before`
    /// (all of them when `before` is `None`).
    ///
    /// # Errors
    /// [`ReadError`].
    pub fn task_run_records(
        &self,
        task: &TaskId,
        before: Option<u64>,
        limit: NonZeroUsize,
    ) -> Result<Vec<SequencedRecord>, ReadError> {
        let snapshot = self.snapshot("history_records")?;
        sequenced::task_run_records(&snapshot, task, before, limit)
    }

    /// The runs of `agent`, in every team, oldest first.
    ///
    /// # Errors
    /// [`ReadError`].
    pub fn runs_of_agent(&self, agent: &AgentName) -> Result<Vec<RunRow>, ReadError> {
        let snapshot = self.snapshot("runs")?;
        let ids = keys(
            &snapshot,
            "runs",
            "SELECT run FROM runs WHERE agent = ?1 ORDER BY at, rowid",
            agent.as_str(),
        )?;
        read_runs(&snapshot, &ids)
    }

    /// One bounded page of covered runs from `after`, by count and estimated metadata `budget`; returns the next run.
    ///
    /// # Errors
    /// [`ReadError`] when the database or a selected row is invalid.
    pub fn covered_page(
        &self,
        filter: &query::LogFilter,
        after: Option<&RunId>,
        limit: NonZeroUsize,
        budget: usize,
    ) -> Result<(Vec<RunRow>, Option<RunId>), ReadError> {
        let snapshot = self.snapshot("runs")?;
        let (ids, next) = covered_rows(&snapshot, filter, after, limit, budget, FirstRun::Admitted, None)?;
        Ok((read_runs(&snapshot, &ids)?, next))
    }
    /// The estimated encoded metadata bytes of `run` as [`Self::covered_page`] counts them; `None` without a start row.
    ///
    /// # Errors
    /// [`ReadError`] when the database cannot be read.
    pub fn run_metadata_size(&self, run: &RunId) -> Result<Option<usize>, ReadError> {
        let snapshot = self.snapshot("runs")?;
        let sql = format!("SELECT {RUN_METADATA_BYTES_SQL} FROM runs r WHERE r.run = ?1");
        let row = snapshot.query_row(&sql, params![run.as_str()], |r| r.get(0));
        let size: Option<i64> = row.optional().map_err(query("runs"))?;
        Ok(size.and_then(|size| usize::try_from(size).ok()))
    }
    /// The run `run`.
    ///
    /// # Errors
    /// [`ReadError`].
    pub fn run(&self, run: &RunId) -> Result<Option<RunRow>, ReadError> {
        let snapshot = self.snapshot("runs")?;
        read_run(&snapshot, run, None)
    }

    /// The steps of `run`, in their order.
    ///
    /// # Errors
    /// [`ReadError`].
    pub fn steps(&self, run: &RunId) -> Result<Vec<Stored<Step>>, ReadError> {
        let snapshot = self.snapshot("steps")?;
        read_steps(&snapshot, run)
    }

    /// The step of `run` right after step `after`, when there is one.
    ///
    /// # Errors
    /// [`ReadError`].
    pub fn step_after(&self, run: &RunId, after: u32) -> Result<Option<Stored<Step>>, ReadError> {
        read_step_after(&self.snapshot("steps")?, run, after)
    }
    /// The recorded steps of a task across all runs, ordered by run start and step number.
    ///
    /// # Errors
    /// [`ReadError`] for unreadable or invalid stored records.
    pub fn steps_of_task(&self, task: &TaskId) -> Result<Vec<Stored<Step>>, ReadError> {
        let snapshot = self.snapshot("steps")?;
        let columns = step_columns(&snapshot, "s.").map_err(query("steps"))?;
        let mut statement = snapshot
            .prepare(&format!(
                "SELECT {columns},s.run \
             FROM runs r JOIN steps s ON s.run=r.run WHERE r.task=?1 ORDER BY r.at,r.rowid,s.n"
            ))
            .map_err(query("steps"))?;
        let mut rows = statement.query(params![task.as_str()]).map_err(query("steps"))?;
        let mut steps = Vec::new();
        while let Some(row) = rows.next().map_err(query("steps"))? {
            let id: String = row.get(STEP_COLUMN_COUNT).map_err(query("steps"))?;
            let run = Row_::of("runs", &id).value("run", RunId::from_str(&id))?;
            steps.push(decode_step(&run, row, None)?);
        }
        Ok(steps)
    }

    /// What `run` changed; `None` when nothing was recorded about it.
    ///
    /// # Errors
    /// [`ReadError`].
    pub fn changes(&self, run: &RunId) -> Result<Option<Stored<RunChanges>>, ReadError> {
        let snapshot = self.snapshot("run_changes")?;
        read_changes(&snapshot, run, None)
    }

    /// The snapshots of the tasks of `round`, by task and then by number; a history before version 12 has none.
    ///
    /// # Errors
    /// [`ReadError`] if a row or database cannot be read.
    pub fn snapshots_of_round(&self, round: &RoundId) -> Result<Vec<SnapshotRecord>, ReadError> {
        let table = "snapshots";
        let snapshot = self.snapshot(table)?;
        if version_of(&snapshot).map_err(query(table))? < SNAPSHOTS_VERSION {
            return Ok(Vec::new());
        }
        let mut statement = snapshot
            .prepare("SELECT task, n, at, commit_id, head, bytes FROM snapshots WHERE round = ?1 ORDER BY task, n")
            .map_err(query(table))?;
        let mut rows = statement.query(params![round.as_str()]).map_err(query(table))?;
        let mut snapshots = Vec::new();
        while let Some(row) = rows.next().map_err(query(table))? {
            let task: String = row.get(0).map_err(query(table))?;
            let n: i64 = row.get(1).map_err(query(table))?;
            let here = Row_::of(table, format!("{round}/{task}/{n}"));
            let number = count(&here, "n", n)?;
            if number == 0 {
                return Err(here.rule("n", "a snapshot number starts at one"));
            }
            let bytes: i64 = row.get(5).map_err(query(table))?;
            snapshots.push(SnapshotRecord {
                round: round.clone(),
                task: here.value("task", TaskId::from_str(&task))?,
                number,
                at: here.value("at", parse_time(&row.get::<_, String>(2).map_err(query(table))?))?,
                commit: here.value(
                    "commit_id",
                    CommitId::from_str(&row.get::<_, String>(3).map_err(query(table))?),
                )?,
                head: here.value(
                    "head",
                    CommitId::from_str(&row.get::<_, String>(4).map_err(query(table))?),
                )?,
                bytes: here.value("bytes", u64::try_from(bytes))?,
            });
        }
        Ok(snapshots)
    }

    /// The prunes of the snapshots of `round`, oldest first; a history before snapshots were pruned has none.
    ///
    /// # Errors
    /// [`ReadError`] if a row or database cannot be read.
    pub fn snapshot_prunes_of_round(&self, round: &RoundId) -> Result<Vec<SnapshotPrune>, ReadError> {
        let table = "snapshots";
        let snapshot = self.snapshot(table)?;
        if version_of(&snapshot).map_err(query(table))? < SNAPSHOT_PRUNES_VERSION {
            return Ok(Vec::new());
        }
        super::snapshot_prunes::read(&snapshot, round)
    }

    /// How many snapshots of `task` the history has in every round, and how many of them a prune removed; none for a database
    /// written before snapshots, and none pruned for one written before the prunes.
    ///
    /// # Errors
    /// [`ReadError`] if a row or database cannot be read.
    pub fn snapshot_counts_of_task(
        &self,
        task: &TaskId,
    ) -> Result<agent_core::snapshot_prune::SnapshotCounts, ReadError> {
        let table = "snapshots";
        let snapshot = self.snapshot(table)?;
        let version = version_of(&snapshot).map_err(query(table))?;
        if version < SNAPSHOTS_VERSION {
            return Ok(agent_core::snapshot_prune::SnapshotCounts::default());
        }
        super::snapshot_prunes::counts_of_task(&snapshot, task, version >= SNAPSHOT_PRUNES_VERSION)
    }

    /// The plan versions of `task`, oldest first; empty for a database written before plans.
    ///
    /// # Errors
    /// [`ReadError`].
    pub fn plan_versions(&self, task: &TaskId) -> Result<Vec<PlanRecord>, ReadError> {
        let snapshot = self.snapshot("plan_versions")?;
        super::plans::read(&snapshot, task)
    }

    /// The step judgements of `task`, oldest first: an empty vector for a database written before judgements, whose table is not
    /// there.
    ///
    /// # Errors
    /// [`ReadError`].
    pub fn step_judgements(&self, task: &TaskId) -> Result<Vec<JudgementRecord>, ReadError> {
        let snapshot = self.snapshot("step_judgements")?;
        super::judgements::read(&snapshot, task)
    }

    /// The usage of `run` as its stream told it; `None` when no usage was written for it, which is "not told".
    ///
    /// # Errors
    /// [`ReadError`].
    pub fn run_usage(&self, run: &RunId) -> Result<Option<agent_core::cli::RunUsage>, ReadError> {
        let snapshot = self.snapshot("run_usage")?;
        super::usage::read(&snapshot, run)
    }

    /// The usage of each of `runs` that has a row, in one read; a run without a row is not in the result.
    ///
    /// # Errors
    /// [`ReadError`].
    pub fn run_usages(
        &self,
        runs: &[RunId],
    ) -> Result<std::collections::BTreeMap<RunId, agent_core::cli::RunUsage>, ReadError> {
        let snapshot = self.snapshot("run_usage")?;
        super::usage::read_many(&snapshot, runs)
    }

    /// How the process of each of `runs` that has a row ended, in one read; a run without a row is not in the result,
    /// and a history made before version 42 has none.
    ///
    /// # Errors
    /// [`ReadError`].
    pub fn run_exits(
        &self,
        runs: &[RunId],
    ) -> Result<std::collections::BTreeMap<RunId, crate::process::ExitReport>, ReadError> {
        let snapshot = self.snapshot("run_exits")?;
        super::exits::read_many(&snapshot, runs)
    }

    /// The latest judgement for each step of `task`.
    ///
    /// # Errors
    /// [`ReadError`].
    pub fn latest_judgements(&self, task: &TaskId) -> Result<HashMap<ItemId, JudgementRecord>, ReadError> {
        let snapshot = self.snapshot("step_judgements")?;
        super::judgements::latest(&snapshot, task)
    }

    /// The last plan version of `task` kept at the end of a run other than `exclude`; `None` when there is none, which
    /// is the first version the daemon keeps of the task, and when the database was written before plans.
    ///
    /// # Errors
    /// [`ReadError`].
    pub fn last_plan_version_before(
        &self,
        task: &TaskId,
        exclude: Option<&RunId>,
    ) -> Result<Option<PlanRecord>, ReadError> {
        let snapshot = self.snapshot("plan_versions")?;
        super::plans::last_before(&snapshot, task, exclude)
    }

    /// Every record of `team` in the order it was written: the stories of its rounds are made of them.
    ///
    /// # Errors
    /// [`ReadError`].
    pub fn team_records(&self, team: &TeamId) -> Result<Vec<SequencedRecord>, ReadError> {
        let snapshot = self.snapshot("history_records")?;
        sequenced::team_records(&snapshot, team, None)
    }

    /// Every record of `round` and the start of its team, in the order they were written; none when the history knows no
    /// such round.
    ///
    /// # Errors
    /// [`ReadError`].
    pub fn round_records(&self, round: &RoundId) -> Result<Vec<SequencedRecord>, ReadError> {
        let snapshot = self.snapshot("history_records")?;
        sequenced::round_records(&snapshot, round, None)
    }

    /// Every record of `selection` in write order, refused when their size passes `limit` bytes or `cancelled` is true.
    ///
    /// # Errors
    /// [`ReadError`] when the history cannot be read or the bounded read stops early.
    pub fn records_within(
        &self,
        selection: &agent_core::story::Selection,
        limit: usize,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Vec<SequencedRecord>, ReadError> {
        let snapshot = self.snapshot("history_records")?;
        let used = Cell::new(0usize);
        let bound = Some(Bound {
            used: &used,
            limit,
            probe: cancelled,
        });
        match selection {
            agent_core::story::Selection::Round(round) => sequenced::round_records(&snapshot, round, bound),
            agent_core::story::Selection::Team(team) => sequenced::team_records(&snapshot, team, bound),
        }
    }

    /// Closed rounds opened in the half-open interval, attributed to their first eligible owner.
    ///
    /// # Errors
    /// [`ReadError`] when the database cannot be read or a round end is unknown.
    pub fn round_facts_between(
        &self,
        from: Timestamp,
        to: Timestamp,
    ) -> Result<Vec<agent_core::model_profile::RoundFacts>, ReadError> {
        profile::read(self, from, to)
    }

    /// Ended runs started in the half-open interval, ordered by start time.
    ///
    /// Usage stays absent when unreported. Commit cuts belong to a run only while it held its task.
    ///
    /// # Errors
    /// [`ReadError`] when a selected row or the database cannot be read.
    pub fn run_facts_between(
        &self,
        from: Timestamp,
        to: Timestamp,
    ) -> Result<Vec<agent_core::model_profile::RunFact>, ReadError> {
        run_facts::read(self, from, to)
    }

    /// Ended-run facts with their identity, start time and historical CLI, in start-time/run-id order.
    ///
    /// # Errors
    /// [`ReadError`] when a selected row or the database cannot be read.
    pub fn run_fact_rows_between(&self, from: Timestamp, to: Timestamp) -> Result<Vec<RunFactRow>, ReadError> {
        run_facts::read_rows(self, from, to)
    }

    /// Closed rounds and ended runs in the half-open interval, bounded by `limit` bytes and stopping when
    /// `cancelled` is true.
    ///
    /// # Errors
    /// [`ReadError`] when the history cannot be read, a selected row is invalid, the facts pass the budget, or the
    /// read is cancelled.
    pub fn model_facts_between_within(
        &self,
        from: Timestamp,
        to: Timestamp,
        limit: usize,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<
        (
            Vec<agent_core::model_profile::RoundFacts>,
            Vec<agent_core::model_profile::RunFact>,
        ),
        ReadError,
    > {
        if cancelled() {
            return Err(ReadError::Cancelled);
        }
        let used = Cell::new(0usize);
        let bound = Some(Bound {
            used: &used,
            limit,
            probe: cancelled,
        });
        let rounds = profile::read_within(self, from, to, bound)?;
        let runs = run_facts::read_within(self, from, to, bound)?;
        Ok((rounds, runs))
    }

    /// The checkpoints of `round`, oldest first.
    ///
    /// # Errors
    /// [`ReadError`].
    pub fn checkpoints_of_round(&self, round: &RoundId) -> Result<Vec<RoundCheckpoint>, ReadError> {
        let mut found = Vec::new();
        for stored in self.round_records(round)? {
            if let agent_core::history::Record::Event(event) = stored.record
                && let agent_core::history::HistoryEvent::Checkpoint {
                    task,
                    head,
                    snapshot,
                    pull_request,
                    draft,
                    ..
                } = event.event
            {
                found.push(RoundCheckpoint {
                    task,
                    head,
                    snapshot,
                    pull_request,
                    draft,
                });
            }
        }
        Ok(found)
    }

    /// The newest checkpoint of `round` that keeps the worktree of `task`, or, when the task has none in the round, the
    /// newest of the round: its account of the work is the round's, whoever held it. `None` when the round has no
    /// checkpoint.
    ///
    /// # Errors
    /// [`ReadError`].
    pub fn last_checkpoint_of_round(
        &self,
        round: &RoundId,
        task: &TaskId,
    ) -> Result<Option<LastCheckpoint>, ReadError> {
        Ok(newest_for(self.round_checkpoints(round)?, task, is_an_item))
    }

    /// The newest checkpoint of `round` that tells how the work of `task` stands, whatever its job: a change of holder and
    /// the end of a run that changed nothing are skipped. `None` when the task has no checkpoint in the round: unlike
    /// [`Reader::last_checkpoint_of_round`] the round's other holders are not asked.
    ///
    /// # Errors
    /// [`ReadError`].
    pub fn last_checkpoint_of_job(&self, round: &RoundId, task: &TaskId) -> Result<Option<LastCheckpoint>, ReadError> {
        let all = self.round_checkpoints(round)?;
        Ok(tells_the_work(&all)
            .into_iter()
            .rev()
            .find(|found| found.task == *task && found.job != agent_core::history::CheckpointJob::Item))
    }

    /// The checkpoints of the jobs of `round` that are not an item's (a worker's request, a review, an investigation),
    /// oldest first.
    ///
    /// # Errors
    /// [`ReadError`].
    pub fn job_checkpoints_of_round(&self, round: &RoundId) -> Result<Vec<LastCheckpoint>, ReadError> {
        Ok(self
            .round_checkpoints(round)?
            .into_iter()
            .filter(|found| found.job != agent_core::history::CheckpointJob::Item)
            .collect())
    }

    /// The checkpoint of `round` that tells a new holder how the work stands: as [`Reader::last_checkpoint_of_round`],
    /// except that a change of holder and the end of a run that left the worktree as the checkpoint before it kept it are
    /// skipped. They are taken at the take-over itself and tell the same work as the checkpoint before them.
    ///
    /// # Errors
    /// [`ReadError`].
    pub fn last_told_checkpoint_of_round(
        &self,
        round: &RoundId,
        task: &TaskId,
    ) -> Result<Option<LastCheckpoint>, ReadError> {
        let all = self.round_checkpoints(round)?;
        let told = tells_the_work(&all);
        Ok(newest_for(told, task, is_an_item))
    }

    /// Every checkpoint of `round` with what it says of the work, oldest first.
    fn round_checkpoints(&self, round: &RoundId) -> Result<Vec<LastCheckpoint>, ReadError> {
        let mut found = Vec::new();
        for stored in self.round_records(round)? {
            let agent_core::history::Record::Event(event) = stored.record else {
                continue;
            };
            let agent_core::history::HistoryEvent::Checkpoint {
                task,
                job,
                tier,
                cause,
                pull_request,
                review_pass,
                head,
                snapshot,
                content,
                ..
            } = event.event
            else {
                continue;
            };
            found.push(LastCheckpoint {
                at: event.at,
                task,
                job,
                tier,
                pull_request,
                review_pass,
                cause,
                head,
                snapshot,
                content,
            });
        }
        Ok(found)
    }

    /// The runs that started at or after `from` and before `to`, oldest first, each with its prompt.
    ///
    /// # Errors
    /// [`ReadError`].
    pub fn prompts_between(&self, from: Timestamp, to: Timestamp) -> Result<Vec<PromptRow>, ReadError> {
        let snapshot = self.snapshot("runs")?;
        let mut statement = snapshot
            .prepare(&format!(
                "SELECT run, at, role, cli, prompt FROM runs WHERE {at} >= ?1 AND {at} < ?2 ORDER BY {at}, rowid",
                at = time_key_sql!("runs.at"),
            ))
            .map_err(query("runs"))?;
        let mut rows = statement
            .query(params![time_key(from), time_key(to)])
            .map_err(query("runs"))?;
        let mut found = Vec::new();
        while let Some(row) = rows.next().map_err(query("runs"))? {
            let id: String = row.get(0).map_err(query("runs"))?;
            let here = Row_::of("runs", id.clone());
            let at: String = row.get(1).map_err(query("runs"))?;
            let role: String = row.get(2).map_err(query("runs"))?;
            let cli: String = row.get(3).map_err(query("runs"))?;
            found.push(PromptRow {
                run: here.value("run", RunId::from_str(&id))?,
                at: here.value("at", parse_time(&at))?,
                role: here.value("role", Role::from_str(&role))?,
                cli: here.value("cli", CliKind::from_str(&cli))?,
                prompt: row.get(4).map_err(query("runs"))?,
            });
        }
        Ok(found)
    }

    /// The usage of each run that started at or after `from` and before `to` and has a usage row, oldest first; a
    /// run without a row is left out.
    ///
    /// # Errors
    /// [`ReadError`].
    pub fn run_usages_between(&self, from: Timestamp, to: Timestamp) -> Result<Vec<RunUsageRow>, ReadError> {
        let snapshot = self.snapshot("runs")?;
        if !has_table(&snapshot)? {
            return Ok(Vec::new());
        }
        let mut statement = snapshot
            .prepare(&format!(
                "SELECT runs.run, runs.at, runs.role, runs.cli, run_usage.first_context, run_usage.last_context, \
                 run_usage.tokens_written, run_usage.cost_usd FROM runs JOIN run_usage ON run_usage.run = runs.run \
                 WHERE {at} >= ?1 AND {at} < ?2 ORDER BY {at}, runs.rowid",
                at = time_key_sql!("runs.at"),
            ))
            .map_err(query("run_usage"))?;
        let mut rows = statement
            .query(params![time_key(from), time_key(to)])
            .map_err(query("run_usage"))?;
        let mut found = Vec::new();
        while let Some(row) = rows.next().map_err(query("run_usage"))? {
            let id: String = row.get(0).map_err(query("runs"))?;
            let here = Row_::of("runs", id.clone());
            let run = here.value("run", RunId::from_str(&id))?;
            let at: String = row.get(1).map_err(query("runs"))?;
            let role: String = row.get(2).map_err(query("runs"))?;
            let cli: String = row.get(3).map_err(query("runs"))?;
            let usage = agent_core::cli::RunUsage {
                first_context: read_count(&run, row.get(4).map_err(query("run_usage"))?)?,
                last_context: read_count(&run, row.get(5).map_err(query("run_usage"))?)?,
                tokens_written: read_count(&run, row.get(6).map_err(query("run_usage"))?)?,
                cost_usd: row.get(7).map_err(query("run_usage"))?,
            };
            found.push((
                run,
                here.value("at", parse_time(&at))?,
                here.value("role", Role::from_str(&role))?,
                here.value("cli", CliKind::from_str(&cli))?,
                usage,
            ));
        }
        Ok(found)
    }

    /// The prompts of the runs of `round`, oldest first.
    ///
    /// # Errors
    /// [`ReadError`].
    pub fn prompts_of_round(&self, round: &RoundId) -> Result<Vec<RoundPrompt>, ReadError> {
        let snapshot = self.snapshot("runs")?;
        let mut statement = snapshot
            .prepare(
                "SELECT runs.run, runs.at, runs.agent, runs.role, runs.prompt, runs.cut FROM run_rounds \
                 JOIN runs ON runs.run = run_rounds.run WHERE run_rounds.round = ?1 ORDER BY runs.at, runs.rowid",
            )
            .map_err(query("runs"))?;
        let mut rows = statement.query(params![round.as_str()]).map_err(query("runs"))?;
        let mut prompts = Vec::new();
        while let Some(row) = rows.next().map_err(query("runs"))? {
            let id: String = row.get(0).map_err(query("runs"))?;
            let here = Row_::of("runs", id.clone());
            let cut: String = row.get(5).map_err(query("runs"))?;
            prompts.push(RoundPrompt {
                run: here.value("run", RunId::from_str(&id))?,
                at: here.value("at", parse_time(&row.get::<_, String>(1).map_err(query("runs"))?))?,
                agent: row.get(2).map_err(query("runs"))?,
                role: here.value("role", Role::from_str(&row.get::<_, String>(3).map_err(query("runs"))?))?,
                prompt: row.get(4).map_err(query("runs"))?,
                was_cut: here.cut(&cut, RUN_CUTS)?.has("prompt"),
            });
        }
        Ok(prompts)
    }
}

/// The fields a team row can cut.
const TEAM_CUTS: &[&str] = &["task_list"];
/// The fields a round row can cut.
const ROUND_CUTS: &[&str] = &["title", "description", "expected_result", "checks", "brief"];
/// The fields a run row can cut.
const RUN_CUTS: &[&str] = &["prompt"];
/// The fields a launch row can cut.
const LAUNCH_CUTS: &[&str] = &["args"];
/// The fields a step row can cut.
const STEP_CUTS: &[&str] = &["text", "path", "tool", "detail"];

/// How many columns [`step_columns`] selects: the position of the column after them.
const STEP_COLUMN_COUNT: usize = 15;

/// The first version of the database whose steps can be the result of a call.
const STEP_RESULTS_VERSION: u32 = 62;

/// The columns [`decode_step`] reads, each with `prefix`. A history before [`STEP_RESULTS_VERSION`] has no columns of a
/// result: they are read as absent, so a step of such a history reads as it did.
fn step_columns(snapshot: &Transaction<'_>, prefix: &str) -> Result<String, rusqlite::Error> {
    let old = [
        "n", "at", "kind", "text", "path", "tool", "detail", "action", "client", "login", "cut",
    ];
    let mut columns: Vec<String> = old.iter().map(|name| format!("{prefix}{name}")).collect();
    if version_of(snapshot)? >= STEP_RESULTS_VERSION {
        columns.extend(["call", "outcome", "exit_code", "duration_ms"].map(|name| format!("{prefix}{name}")));
    } else {
        columns.extend(["NULL"; 4].map(str::to_owned));
    }
    Ok(columns.join(","))
}
/// The fields a run end row can cut.
const END_CUTS: &[&str] = &["final_message"];
/// The fields a commit row can cut.
const COMMIT_CUTS: &[&str] = &["subject"];

/// The first column of the rows `sql` gives for `key`.
fn keys(snapshot: &Transaction<'_>, table: &'static str, sql: &str, key: &str) -> Result<Vec<String>, ReadError> {
    let mut statement = snapshot.prepare(sql).map_err(query(table))?;
    let rows = statement
        .query_map(params![key], |row| row.get(0))
        .map_err(query(table))?
        .collect::<Result<_, _>>()
        .map_err(query(table))?;
    Ok(rows)
}

/// The agent names of a JSON list column.
fn names(row: &Row_, column: &'static str, text: &str) -> Result<Vec<AgentName>, ReadError> {
    let list: Vec<String> = row.value(column, serde_json::from_str(text))?;
    list.iter()
        .map(|name| row.value(column, AgentName::from_str(name)))
        .collect()
}

/// A position as the number it is.
fn position(row: &Row_, value: i64) -> Result<NonZeroU32, ReadError> {
    let number = count(row, "position", value)?;
    NonZeroU32::new(number).ok_or_else(|| row.rule("position", "a position counts from 1"))
}

/// The steps of `run`, in their order.
/// The newest step of `run` that is a tool call: a command, a file edit, a bus call or another tool call.
fn read_newest_tool_call(snapshot: &Transaction<'_>, run: &RunId) -> Result<Option<Stored<Step>>, ReadError> {
    let kinds = [
        StepKind::Command,
        StepKind::FileEdit,
        StepKind::BusCall,
        StepKind::ToolCall,
    ]
    .map(|kind| kind.to_string());
    let columns = step_columns(snapshot, "").map_err(query("steps"))?;
    let mut statement = snapshot
        .prepare(&format!(
            "SELECT {columns} FROM steps \
             WHERE run = ?1 AND kind IN (?2, ?3, ?4, ?5) ORDER BY n DESC LIMIT 1"
        ))
        .map_err(query("steps"))?;
    let [first, second, third, fourth] = kinds;
    let mut rows = statement
        .query(params![run.as_str(), first, second, third, fourth])
        .map_err(query("steps"))?;
    match rows.next().map_err(query("steps"))? {
        Some(row) => decode_step(run, row, None).map(Some),
        None => Ok(None),
    }
}

/// The step of `run` right after step `number`, when there is one.
fn read_step_after(snapshot: &Transaction<'_>, run: &RunId, number: u32) -> Result<Option<Stored<Step>>, ReadError> {
    let columns = step_columns(snapshot, "").map_err(query("steps"))?;
    let mut statement = snapshot
        .prepare(&format!(
            "SELECT {columns} FROM steps \
             WHERE run = ?1 AND n > ?2 ORDER BY n LIMIT 1"
        ))
        .map_err(query("steps"))?;
    let mut rows = statement.query(params![run.as_str(), number]).map_err(query("steps"))?;
    match rows.next().map_err(query("steps"))? {
        Some(row) => decode_step(run, row, None).map(Some),
        None => Ok(None),
    }
}

fn read_steps(snapshot: &Transaction<'_>, run: &RunId) -> Result<Vec<Stored<Step>>, ReadError> {
    let columns = step_columns(snapshot, "").map_err(query("steps"))?;
    let mut statement = snapshot
        .prepare(&format!("SELECT {columns} FROM steps WHERE run = ?1 ORDER BY n"))
        .map_err(query("steps"))?;
    let mut rows = statement.query(params![run.as_str()]).map_err(query("steps"))?;
    let mut steps = Vec::new();
    while let Some(row) = rows.next().map_err(query("steps"))? {
        steps.push(decode_step(run, row, None)?);
    }
    Ok(steps)
}

/// The step `number` of `run`, when the history has it, within the shared budget `b`.
fn read_step(
    snapshot: &Transaction<'_>,
    run: &RunId,
    number: u32,
    b: Limit<'_>,
) -> Result<Option<Stored<Step>>, ReadError> {
    check_sql(
        snapshot,
        "steps",
        "SELECT COALESCE((SELECT COALESCE(octet_length(text), 0) + COALESCE(octet_length(path), 0) \
         + COALESCE(octet_length(tool), 0) + COALESCE(octet_length(detail), 0) \
         + COALESCE(octet_length(action), 0) + COALESCE(octet_length(client), 0) \
         + COALESCE(octet_length(login), 0) + COALESCE(octet_length(cut), 0) \
         FROM steps WHERE run = ?1 AND n = ?2), 0)",
        params![run.as_str(), number],
        b,
    )?;
    let columns = step_columns(snapshot, "").map_err(query("steps"))?;
    let mut statement = snapshot
        .prepare(&format!("SELECT {columns} FROM steps WHERE run = ?1 AND n = ?2"))
        .map_err(query("steps"))?;
    let mut rows = statement.query(params![run.as_str(), number]).map_err(query("steps"))?;
    match rows.next().map_err(query("steps"))? {
        Some(row) => decode_step(run, row, b).map(Some),
        None => Ok(None),
    }
}

fn read_team(snapshot: &Transaction<'_>, team: &TeamId, b: Limit<'_>) -> Result<Option<Stored<TeamStart>>, ReadError> {
    check_sql(
        snapshot,
        "teams",
        "SELECT COALESCE((SELECT COALESCE(octet_length(repo), 0) \
         + COALESCE(octet_length(base_branch), 0) + COALESCE(octet_length(merge_mode), 0) \
         + COALESCE(octet_length(task_list), 0) + COALESCE(octet_length(cut), 0) \
         FROM teams WHERE team = ?1), 0)",
        params![team.as_str()],
        b,
    )?;
    let here = Row_::of("teams", team.as_str());
    let found = snapshot
        .query_row(
            "SELECT at, repo, base_branch, merge_mode, task_list, cut FROM teams WHERE team = ?1",
            params![team.as_str()],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                ))
            },
        )
        .optional()
        .map_err(query("teams"))?;
    let Some((at, repo, base, merge, task_list, cut)) = found else {
        return Ok(None);
    };
    let bytes = 64 + at.len() + repo.len() + base.len() + merge.len() + task_list.len() + cut.len();
    take(b, bytes)?;
    let plan = read_plan(snapshot, team, b)?;
    let value = TeamStart {
        team: team.clone(),
        at: here.value("at", parse_time(&at))?,
        repo,
        base_branch: here.value("base_branch", BranchName::from_str(&base))?,
        merge: here.value("merge_mode", MergeMode::from_str(&merge))?,
        task_list,
        plan,
    };
    Ok(Some(Stored {
        value,
        cut: here.cut(&cut, TEAM_CUTS)?,
    }))
}

fn read_plan(snapshot: &Transaction<'_>, team: &TeamId, b: Limit<'_>) -> Result<Vec<PlanEntry>, ReadError> {
    check_sql(
        snapshot,
        "plan",
        "SELECT COALESCE(SUM(COALESCE(octet_length(agent), 0) + COALESCE(octet_length(role), 0) \
         + COALESCE(octet_length(how), 0) + COALESCE(octet_length(drawn_among), 0)), 0) \
         FROM plan WHERE team = ?1",
        params![team.as_str()],
        b,
    )?;
    let mut statement = snapshot
        .prepare("SELECT position, agent, role, how, drawn_among FROM plan WHERE team = ?1 ORDER BY position")
        .map_err(query("plan"))?;
    let mut rows = statement.query(params![team.as_str()]).map_err(query("plan"))?;
    let mut plan = Vec::new();
    while let Some(row) = rows.next().map_err(query("plan"))? {
        let number: i64 = row.get(0).map_err(query("plan"))?;
        let here = Row_::of("plan", format!("{team} {number}"));
        let agent: String = row.get(1).map_err(query("plan"))?;
        let role: String = row.get(2).map_err(query("plan"))?;
        let how: String = row.get(3).map_err(query("plan"))?;
        let among: Option<String> = row.get(4).map_err(query("plan"))?;
        let bytes = 64 + agent.len() + role.len() + how.len() + among.as_ref().map_or(0, String::len);
        take(b, bytes)?;
        let kind = here.value("how", agent_core::history::HowKind::from_str(&how))?;
        if kind != agent_core::history::HowKind::Drawn {
            here.absent("drawn_among", among.as_ref())?;
        }
        let role = here.value("role", Role::from_str(&role))?;
        if role == Role::Reviewer {
            return Err(here.rule("role", "a reviewer is not a team participant"));
        }
        let how = match kind {
            agent_core::history::HowKind::Named => HowChosen::Named,
            agent_core::history::HowKind::NamedByFlag => HowChosen::NamedByFlag,
            agent_core::history::HowKind::NamedByLine => HowChosen::NamedByLine,
            agent_core::history::HowKind::ConfiguredOrder => HowChosen::ConfiguredOrder,
            agent_core::history::HowKind::Drawn => HowChosen::Drawn {
                among: names(&here, "drawn_among", here.needed("drawn_among", among.as_deref())?)?,
            },
        };
        plan.push(PlanEntry {
            agent: here.value("agent", AgentName::from_str(&agent))?,
            position: position(&here, number)?,
            role,
            how,
        });
    }
    Ok(plan)
}

/// The time of the last `round_closed` record of `round`, `None` when there is none.
///
/// # Errors
/// [`ReadError`] when the query fails or the stored time does not parse.
fn read_round_closed(snapshot: &Transaction<'_>, round: &RoundId) -> Result<Option<Timestamp>, ReadError> {
    let here = Row_::of("history_records", round.as_str());
    let at = snapshot
        .query_row(
            "SELECT at FROM history_records WHERE kind = 'round_closed' AND json_extract(payload, '$.round') = ?1 \
             ORDER BY sequence DESC LIMIT 1",
            params![round.as_str()],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(query("history_records"))?;
    at.map(|text| here.value("at", text.parse::<Timestamp>())).transpose()
}

fn read_round(
    snapshot: &Transaction<'_>,
    round: &RoundId,
    b: Limit<'_>,
) -> Result<Option<Stored<RoundOpening>>, ReadError> {
    check_sql(
        snapshot,
        "rounds",
        "SELECT COALESCE((SELECT COALESCE(octet_length(team), 0) + COALESCE(octet_length(at), 0) \
         + COALESCE(octet_length(item), 0) + COALESCE(octet_length(title), 0) \
         + COALESCE(octet_length(description), 0) + COALESCE(octet_length(expected_result), 0) \
         + COALESCE(octet_length(checks), 0) + COALESCE(octet_length(brief), 0) \
         + COALESCE(octet_length(cut), 0) FROM rounds WHERE round = ?1), 0)",
        params![round.as_str()],
        b,
    )?;
    let here = Row_::of("rounds", round.as_str());
    let found = snapshot
        .query_row(
            "SELECT team, at, item, title, description, expected_result, checks, brief, cut FROM rounds WHERE round = ?1",
            params![round.as_str()],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, Option<String>>(5)?,
                    row.get::<_, Option<String>>(6)?,
                    row.get::<_, Option<String>>(7)?,
                    row.get::<_, String>(8)?,
                ))
            },
        )
        .optional()
        .map_err(query("rounds"))?;
    let Some((team, at, item, title, description, expected, checks, brief, cut)) = found else {
        return Ok(None);
    };
    let bytes = 64
        + team.len()
        + at.len()
        + item.as_ref().map_or(0, String::len)
        + title.as_ref().map_or(0, String::len)
        + description.as_ref().map_or(0, String::len)
        + expected.as_ref().map_or(0, String::len)
        + checks.as_ref().map_or(0, String::len)
        + brief.as_ref().map_or(0, String::len)
        + cut.len();
    take(b, bytes)?;
    let subject = match (item, brief) {
        (Some(item), None) => RoundSubject::Item(ItemText {
            item: here.value("item", ItemId::from_str(&item))?,
            title: here.needed("title", title.as_deref())?.to_owned(),
            description: here.needed("description", description.as_deref())?.to_owned(),
            expected_result: expected,
            checks,
        }),
        (None, Some(brief)) => {
            here.absent("title", title.as_ref())?;
            here.absent("description", description.as_ref())?;
            here.absent("expected_result", expected.as_ref())?;
            here.absent("checks", checks.as_ref())?;
            RoundSubject::Brief(brief)
        }
        (Some(_), Some(_)) | (None, None) => {
            return Err(here.rule(
                "brief",
                "a round is about an item or has a brief, not both and not neither",
            ));
        }
    };
    Ok(Some(Stored {
        value: RoundOpening {
            round: round.clone(),
            team: here.value("team", TeamId::from_str(&team))?,
            at: here.value("at", parse_time(&at))?,
            subject,
        },
        cut: here.cut(&cut, ROUND_CUTS)?,
    }))
}

/// Whether a covered page admits a first run that alone passes its budget.
#[derive(Clone, Copy, PartialEq, Eq)]
enum FirstRun {
    /// Admit the first run so a caller paginating makes progress.
    Admitted,
    /// Refuse a run that passes the budget before it is decoded.
    Refused,
}

/// The ids and next run of a covered page, by count and estimated metadata `budget`.
fn covered_rows(
    snapshot: &Transaction<'_>,
    filter: &query::LogFilter,
    after: Option<&RunId>,
    limit: NonZeroUsize,
    budget: usize,
    first_run: FirstRun,
    cancelled: Option<&dyn Fn() -> bool>,
) -> Result<(Vec<String>, Option<RunId>), ReadError> {
    let sql = format!(
        "SELECT r.run, {RUN_METADATA_BYTES_SQL} FROM runs r WHERE COALESCE(?1, ?2, ?3, ?4, ?5) IS NOT NULL \
         AND (?1 IS NULL OR r.run = ?1) AND (?2 IS NULL OR r.task = ?2) AND (?3 IS NULL OR r.agent = ?3) \
         AND (?5 IS NULL OR r.team = ?5) AND (?4 IS NULL OR r.run IN (SELECT run FROM run_rounds WHERE round=?4)) \
         AND (?6 IS NULL OR (r.at, r.rowid) >= (SELECT at, rowid FROM runs WHERE run = ?6)) \
         ORDER BY r.at, r.rowid LIMIT ?7"
    );
    let mut statement = snapshot.prepare(&sql).map_err(query("runs"))?;
    let rows: Vec<(String, i64)> = statement
        .query_map(
            params![
                filter.run.as_ref().map(ToString::to_string),
                filter.task.as_ref().map(ToString::to_string),
                filter.agent.as_ref().map(ToString::to_string),
                filter.round.as_ref().map(ToString::to_string),
                filter.team.as_ref().map(ToString::to_string),
                after.map(RunId::as_str),
                i64::try_from(limit.get().saturating_add(1)).unwrap_or(i64::MAX),
            ],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(query("runs"))?
        .collect::<Result<_, _>>()
        .map_err(query("runs"))?;
    let (mut ids, mut next, mut total) = (Vec::new(), None, 0i64);
    for (id, size) in &rows {
        if cancelled.is_some_and(|probe| probe()) {
            return Err(ReadError::Cancelled);
        }
        let exceeds = total.saturating_add(*size) > i64::try_from(budget).unwrap_or(i64::MAX);
        if exceeds && first_run == FirstRun::Refused {
            return Err(ReadError::TooLarge { limit: budget });
        }
        if ids.len() == limit.get() || (exceeds && !ids.is_empty()) {
            next = Some(Row_::of("runs", id).value("run", RunId::from_str(id))?);
            break;
        }
        total = total.saturating_add(*size);
        ids.push(id.clone());
    }
    Ok((ids, next))
}

fn read_runs(snapshot: &Transaction<'_>, ids: &[String]) -> Result<Vec<RunRow>, ReadError> {
    let mut runs = Vec::with_capacity(ids.len());
    for id in ids {
        let run = RunId::from_str(id).map_err(|source| Row_::of("runs", id.clone()).problem("run", source.into()))?;
        runs.extend(read_run(snapshot, &run, None)?);
    }
    Ok(runs)
}

/// Decodes the runs of `ids` within `limit` bytes, refusing cancellation while decoding.
fn read_runs_within(
    snapshot: &Transaction<'_>,
    ids: &[String],
    limit: usize,
    cancelled: &dyn Fn() -> bool,
) -> Result<Vec<RunRow>, ReadError> {
    let used = Cell::new(0usize);
    let bound = Some(Bound {
        used: &used,
        limit,
        probe: cancelled,
    });
    let mut runs = Vec::with_capacity(ids.len());
    for id in ids {
        if cancelled() {
            return Err(ReadError::Cancelled);
        }
        let run = RunId::from_str(id).map_err(|source| Row_::of("runs", id.clone()).problem("run", source.into()))?;
        runs.extend(read_run(snapshot, &run, bound)?);
    }
    Ok(runs)
}

fn read_run(snapshot: &Transaction<'_>, run: &RunId, b: Limit<'_>) -> Result<Option<RunRow>, ReadError> {
    let Some(start) = read_run_start(snapshot, run, b)? else {
        return Ok(None);
    };
    let launch = read_launch(snapshot, run, b)?;
    let end = read_end(snapshot, run, b)?;
    if let Some(end) = &end
        && end.value.at < start.value.at
    {
        return Err(Row_::of("run_ends", run.as_str()).rule("at", "a run cannot end before it started"));
    }
    Ok(Some(RunRow {
        start,
        launch,
        end,
        stop_cause: read_stop_cause(snapshot, run)?,
    }))
}

/// A supplemental harness cause; older histories and human stops have no row.
fn read_stop_cause(snapshot: &Transaction<'_>, run: &RunId) -> Result<Option<StopCause>, ReadError> {
    let table = "run_stop_causes";
    if version_of(snapshot).map_err(query(table))? < STOP_CAUSES_VERSION {
        return Ok(None);
    }
    let cause: Option<String> = snapshot
        .query_row(
            "SELECT cause FROM runs LEFT JOIN run_stop_causes USING (run) WHERE run = ?1",
            params![run.as_str()],
            |row| row.get(0),
        )
        .optional()
        .map_err(query(table))?
        .flatten();
    cause
        .map(|cause| match cause.as_str() {
            "commit_cut" => Ok(StopCause::CommitCut),
            "round_overdue" => Ok(StopCause::RoundOverdue),
            "lead_shift" => Ok(StopCause::LeadShift),
            "swap" => Ok(StopCause::Swap),
            "outside_round" => Ok(StopCause::OutsideRound),
            "silent_opinion" => Ok(StopCause::SilentOpinion),
            "investigation" => Ok(StopCause::Investigation),
            "worker_seconds" => Ok(StopCause::WorkerSeconds),
            _ => Err(Row_::of(table, run.as_str()).rule("cause", "a stop cause must name a harness stop")),
        })
        .transpose()
}

/// The reason of a run, from its columns.
fn read_why(
    here: &Row_,
    why: &str,
    item: Option<&str>,
    asked_by: Option<&str>,
    pass: Option<i64>,
    pr: Option<i64>,
) -> Result<RunWhy, ReadError> {
    let pass_number = pass.map(|value| count(here, "why_pass", value)).transpose()?;
    let kind = here.value("why", WhyKind::from_str(why))?;
    if kind != WhyKind::Item {
        here.absent("why_item", item.as_ref())?;
    }
    if kind != WhyKind::Request {
        here.absent("why_asked_by", asked_by.as_ref())?;
    }
    if !matches!(kind, WhyKind::FixPass | WhyKind::Review | WhyKind::SecondOpinion) {
        here.absent("why_pass", pass.as_ref())?;
    }
    if !matches!(kind, WhyKind::Review | WhyKind::SecondOpinion) {
        here.absent("why_pr", pr.as_ref())?;
    }
    match kind {
        WhyKind::Item => Ok(RunWhy::Item {
            item: here.value("why_item", ItemId::from_str(here.needed("why_item", item)?))?,
        }),
        WhyKind::Request => Ok(RunWhy::Request {
            asked_by: asked_by
                .map(|id| here.value("why_asked_by", RunId::from_str(id)))
                .transpose()?,
        }),
        WhyKind::FixPass => {
            let number = pass_number
                .and_then(NonZeroU32::new)
                .ok_or_else(|| here.rule("why_pass", "a fix pass counts from 1"))?;
            Ok(RunWhy::FixPass { number })
        }
        WhyKind::Review | WhyKind::SecondOpinion => {
            let pass = pass_number.ok_or_else(|| here.rule("why_pass", "a review has a pass"))?;
            let pr = pr
                .map(|value| count(here, "why_pr", value))
                .transpose()?
                .and_then(NonZeroU32::new)
                .ok_or_else(|| here.rule("why_pr", "a review has a pull request"))?;
            let pr = PrNumber::new(pr);
            if kind == WhyKind::SecondOpinion {
                Ok(RunWhy::SecondOpinion { pr, pass })
            } else {
                Ok(RunWhy::Review { pr, pass })
            }
        }
        WhyKind::FirstRun => Ok(RunWhy::FirstRun),
        WhyKind::WakeUp => Ok(RunWhy::WakeUp),
        WhyKind::AskHuman => Ok(RunWhy::AskHuman),
        WhyKind::VerdictMissing => Ok(RunWhy::VerdictMissing),
        WhyKind::Checks => Ok(RunWhy::Checks),
        WhyKind::Answers => Ok(RunWhy::Answers),
        WhyKind::ResumedByHuman => Ok(RunWhy::ResumedByHuman),
        WhyKind::Continuation => Ok(RunWhy::Continuation),
        WhyKind::TurnLimit => Ok(RunWhy::TurnLimit),
    }
}

fn read_run_start(
    snapshot: &Transaction<'_>,
    run: &RunId,
    b: Limit<'_>,
) -> Result<Option<Stored<RunStart>>, ReadError> {
    check_sql(
        snapshot,
        "runs",
        "SELECT COALESCE((SELECT COALESCE(octet_length(prompt), 0) FROM runs WHERE run = ?1), 0)",
        params![run.as_str()],
        b,
    )?;
    let here = Row_::of("runs", run.as_str());
    let found = snapshot
        .query_row(
            "SELECT team, task, at, agent, tier, cli, model, role, why, why_item, why_asked_by, why_pass, why_pr, prompt, \
             worktree, branch, session, cut FROM runs WHERE run = ?1",
            params![run.as_str()],
            |row| {
                Ok(RunColumns {
                    team: row.get(0)?,
                    task: row.get(1)?,
                    at: row.get(2)?,
                    agent: row.get(3)?,
                    tier: row.get(4)?,
                    cli: row.get(5)?,
                    model: row.get(6)?,
                    role: row.get(7)?,
                    why: row.get(8)?,
                    why_item: row.get(9)?,
                    why_asked_by: row.get(10)?,
                    why_pass: row.get(11)?,
                    why_pr: row.get(12)?,
                    prompt: row.get(13)?,
                    worktree: row.get(14)?,
                    branch: row.get(15)?,
                    session: row.get(16)?,
                    cut: row.get(17)?,
                })
            },
        )
        .optional()
        .map_err(query("runs"))?;
    let Some(columns) = found else {
        return Ok(None);
    };
    let bytes = 64
        + columns.team.len()
        + columns.task.len()
        + columns.at.len()
        + columns.agent.len()
        + columns.tier.len()
        + columns.cli.len()
        + columns.model.as_ref().map_or(0, String::len)
        + columns.role.len()
        + columns.why.len()
        + columns.why_item.as_ref().map_or(0, String::len)
        + columns.why_asked_by.as_ref().map_or(0, String::len)
        + columns.prompt.len()
        + columns.worktree.len()
        + columns.branch.len()
        + columns.session.as_ref().map_or(0, String::len)
        + columns.cut.len();
    take(b, bytes)?;
    let rounds = read_run_rounds(snapshot, run, b)?;
    let value = RunStart {
        run: run.clone(),
        team: here.value("team", TeamId::from_str(&columns.team))?,
        task: here.value("task", TaskId::from_str(&columns.task))?,
        at: here.value("at", parse_time(&columns.at))?,
        agent: AgentIdentity {
            name: columns.agent,
            tier: here.value("tier", Tier::from_str(&columns.tier))?,
            cli: here.value("cli", CliKind::from_str(&columns.cli))?,
            model: columns
                .model
                .as_deref()
                .map(|model| here.value("model", ModelName::from_str(model)))
                .transpose()?,
        },
        role: here.value("role", Role::from_str(&columns.role))?,
        rounds,
        why: read_why(
            &here,
            &columns.why,
            columns.why_item.as_deref(),
            columns.why_asked_by.as_deref(),
            columns.why_pass,
            columns.why_pr,
        )?,
        prompt: columns.prompt,
        worktree: here.value("worktree", AbsolutePath::from_str(&columns.worktree))?,
        branch: here.value("branch", BranchName::from_str(&columns.branch))?,
        session: columns
            .session
            .as_deref()
            .map(|session| here.value("session", SessionId::from_str(session)))
            .transpose()?,
    };
    Ok(Some(Stored {
        value,
        cut: here.cut(&columns.cut, RUN_CUTS)?,
    }))
}

/// The columns of a row of `runs`, as text and numbers.
struct RunColumns {
    team: String,
    task: String,
    at: String,
    agent: String,
    tier: String,
    cli: String,
    model: Option<String>,
    role: String,
    why: String,
    why_item: Option<String>,
    why_asked_by: Option<String>,
    why_pass: Option<i64>,
    why_pr: Option<i64>,
    prompt: String,
    worktree: String,
    branch: String,
    session: Option<String>,
    cut: String,
}

fn read_run_rounds(snapshot: &Transaction<'_>, run: &RunId, b: Limit<'_>) -> Result<Vec<RoundId>, ReadError> {
    check_sql(
        snapshot,
        "run_rounds",
        "SELECT COALESCE(SUM(COALESCE(octet_length(round), 0)), 0) FROM run_rounds WHERE run = ?1",
        params![run.as_str()],
        b,
    )?;
    let mut statement = snapshot
        .prepare("SELECT round FROM run_rounds WHERE run = ?1 ORDER BY position")
        .map_err(query("run_rounds"))?;
    let mut rows = statement.query(params![run.as_str()]).map_err(query("run_rounds"))?;
    let mut rounds = Vec::new();
    while let Some(row) = rows.next().map_err(query("run_rounds"))? {
        let round: String = row.get(0).map_err(query("run_rounds"))?;
        take(b, 64 + round.len())?;
        rounds.push(round);
    }
    let here = Row_::of("run_rounds", run.as_str());
    rounds
        .iter()
        .map(|round| here.value("round", RoundId::from_str(round)))
        .collect()
}

fn read_launch(snapshot: &Transaction<'_>, run: &RunId, b: Limit<'_>) -> Result<Option<Stored<Launch>>, ReadError> {
    check_sql(
        snapshot,
        "launches",
        "SELECT COALESCE((SELECT COALESCE(octet_length(at), 0) + COALESCE(octet_length(program), 0) \
         + COALESCE(octet_length(args), 0) + COALESCE(octet_length(working_dir), 0) \
         + COALESCE(octet_length(head), 0) + COALESCE(octet_length(env_names), 0) \
         + COALESCE(octet_length(cut), 0) FROM launches WHERE run = ?1), 0)",
        params![run.as_str()],
        b,
    )?;
    let here = Row_::of("launches", run.as_str());
    let found = snapshot
        .query_row(
            "SELECT at, program, args, working_dir, head, env_names, prompt_in_file, cut FROM launches WHERE run = ?1",
            params![run.as_str()],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, bool>(6)?,
                    row.get::<_, String>(7)?,
                ))
            },
        )
        .optional()
        .map_err(query("launches"))?;
    let Some((at, program, args, working_dir, head, env_names, in_file, cut)) = found else {
        return Ok(None);
    };
    let bytes = 64
        + at.len()
        + program.len()
        + args.len()
        + working_dir.len()
        + head.as_ref().map_or(0, String::len)
        + env_names.len()
        + cut.len();
    take(b, bytes)?;
    let env: Vec<String> = here.value("env_names", serde_json::from_str(&env_names))?;
    let value = Launch {
        run: run.clone(),
        at: here.value("at", parse_time(&at))?,
        program,
        args: here.value("args", serde_json::from_str(&args))?,
        working_dir: here.value("working_dir", AbsolutePath::from_str(&working_dir))?,
        head: head
            .as_deref()
            .map(|head| here.value("head", CommitId::from_str(head)))
            .transpose()?,
        env_names: env
            .iter()
            .map(|name| here.value("env_names", EnvName::from_str(name)))
            .collect::<Result<_, _>>()?,
        prompt_in_file: in_file,
    };
    Ok(Some(Stored {
        value,
        cut: here.cut(&cut, LAUNCH_CUTS)?,
    }))
}

fn read_end(snapshot: &Transaction<'_>, run: &RunId, b: Limit<'_>) -> Result<Option<Stored<RunEndRecord>>, ReadError> {
    check_sql(
        snapshot,
        "run_ends",
        "SELECT COALESCE((SELECT COALESCE(octet_length(at), 0) + COALESCE(octet_length(how), 0) \
         + COALESCE(octet_length(outcome), 0) + COALESCE(octet_length(resets_at), 0) \
         + COALESCE(octet_length(final_message), 0) + COALESCE(octet_length(cut), 0) \
         FROM run_ends WHERE run = ?1), 0)",
        params![run.as_str()],
        b,
    )?;
    let here = Row_::of("run_ends", run.as_str());
    let found = snapshot
        .query_row(
            "SELECT at, how, outcome, exit_code, resets_at, final_message, cut FROM run_ends WHERE run = ?1",
            params![run.as_str()],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<i64>>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, Option<String>>(5)?,
                    row.get::<_, String>(6)?,
                ))
            },
        )
        .optional()
        .map_err(query("run_ends"))?;
    let Some((at, how, outcome, exit_code, resets_at, final_message, cut)) = found else {
        return Ok(None);
    };
    let bytes = 64
        + at.len()
        + how.len()
        + outcome.as_ref().map_or(0, String::len)
        + resets_at.as_ref().map_or(0, String::len)
        + final_message.as_ref().map_or(0, String::len)
        + cut.len();
    take(b, bytes)?;
    let end = match here.value("how", EndKind::from_str(&how))? {
        EndKind::Reported => {
            here.absent("exit_code", exit_code.as_ref())?;
            here.absent("resets_at", resets_at.as_ref())?;
            let outcome = here.needed("outcome", outcome.as_deref())?;
            RunEnd::Reported {
                outcome: here.value("outcome", RunOutcome::from_str(outcome))?,
            }
        }
        EndKind::NoStatus => {
            here.absent("outcome", outcome.as_ref())?;
            here.absent("resets_at", resets_at.as_ref())?;
            RunEnd::NoStatus {
                exit_code: exit_code
                    .map(|code| here.value("exit_code", i32::try_from(code)))
                    .transpose()?,
            }
        }
        EndKind::QuotaExhausted => {
            here.absent("outcome", outcome.as_ref())?;
            here.absent("exit_code", exit_code.as_ref())?;
            RunEnd::QuotaExhausted {
                resets_at: resets_at
                    .as_deref()
                    .map(|text| here.value("resets_at", parse_time(text)))
                    .transpose()?,
            }
        }
        kind @ (EndKind::TurnLimit | EndKind::RateLimited | EndKind::Hung | EndKind::Stopped) => {
            here.absent("outcome", outcome.as_ref())?;
            here.absent("exit_code", exit_code.as_ref())?;
            here.absent("resets_at", resets_at.as_ref())?;
            match kind {
                EndKind::TurnLimit => RunEnd::TurnLimit,
                EndKind::RateLimited => RunEnd::RateLimited,
                EndKind::Hung => RunEnd::Hung,
                EndKind::Reported | EndKind::NoStatus | EndKind::QuotaExhausted | EndKind::Stopped => RunEnd::Stopped,
            }
        }
    };
    Ok(Some(Stored {
        value: RunEndRecord {
            run: run.clone(),
            at: here.value("at", parse_time(&at))?,
            end,
            final_message,
        },
        cut: here.cut(&cut, END_CUTS)?,
    }))
}

/// The time the run ended, when it has an end record, without reading its final message.
fn read_end_at(snapshot: &Transaction<'_>, run: &RunId) -> Result<Option<Timestamp>, ReadError> {
    let here = Row_::of("run_ends", run.as_str());
    let at = snapshot
        .query_row("SELECT at FROM run_ends WHERE run = ?1", params![run.as_str()], |row| {
            row.get::<_, String>(0)
        })
        .optional()
        .map_err(query("run_ends"))?;
    at.map(|text| here.value("at", parse_time(&text))).transpose()
}

fn all_absent(here: &Row_, fields: &[(&'static str, &Option<String>)]) -> Result<(), ReadError> {
    for (column, value) in fields {
        here.absent(column, value.as_ref())?;
    }
    Ok(())
}

fn decode_control(
    here: &Row_,
    action: Option<&str>,
    client: Option<&str>,
    login: Option<&str>,
) -> Result<ActivityEvent, ReadError> {
    let action = here.value("action", ControlAction::from_str(here.needed("action", action)?))?;
    let by = match here.value("client", ClientKind::from_str(here.needed("client", client)?))? {
        ClientKind::Cli => {
            here.absent("login", login.as_ref())?;
            Client::Cli
        }
        ClientKind::Dashboard => Client::Dashboard {
            login: here.value("login", TailscaleLogin::from_str(here.needed("login", login)?))?,
        },
    };
    Ok(ActivityEvent::Control { action, by })
}

/// The columns of a step that only a result has.
struct StepResultColumns {
    /// The number of the step the result is of.
    call: Option<i64>,
    /// `ok` or `failed`.
    outcome: Option<String>,
    /// The exit code of a command, when the CLI recorded one.
    exit_code: Option<i64>,
    /// How long the call took, in milliseconds, when the CLI recorded it.
    duration_ms: Option<i64>,
}

impl StepResultColumns {
    /// Refuses a row whose kind has no result and that holds a column of one.
    fn refuse_for(&self, here: &Row_) -> Result<(), ReadError> {
        here.absent("call", self.call.as_ref())?;
        here.absent("outcome", self.outcome.as_ref())?;
        here.absent("exit_code", self.exit_code.as_ref())?;
        here.absent("duration_ms", self.duration_ms.as_ref())
    }
}

fn decode_result(
    here: &Row_,
    label: String,
    failure: Option<String>,
    columns: &StepResultColumns,
) -> Result<ActivityEvent, ReadError> {
    let call = columns
        .call
        .ok_or_else(|| here.rule("call", "a result needs the step of its call"))?;
    let call = here.value("call", u32::try_from(call))?;
    let outcome = match here.needed("outcome", columns.outcome.as_deref())? {
        "ok" => CallOutcome::Ok,
        "failed" => CallOutcome::Failed,
        _ => return Err(here.rule("outcome", "an outcome is ok or failed")),
    };
    let duration = columns
        .duration_ms
        .map(|millis| {
            here.value("duration_ms", u64::try_from(millis))
                .map(Duration::from_millis)
        })
        .transpose()?;
    Ok(ActivityEvent::Ended {
        call: NonZeroU32::new(call).ok_or_else(|| here.rule("call", "steps count from 1"))?,
        label,
        result: CallResult {
            outcome,
            exit_code: columns.exit_code,
            duration,
            failure,
        },
    })
}

/// The columns of a step row after its number, time and kind.
struct StepColumns {
    /// The text of a message, command, error, info or the label of a result.
    text: Option<String>,
    /// The file of a file edit.
    path: Option<String>,
    /// The tool of a bus or tool call.
    tool: Option<String>,
    /// The arguments or summary of a call, or the failure of a result.
    detail: Option<String>,
    /// What a control did.
    action: Option<String>,
    /// Who used a control.
    client: Option<String>,
    /// The login of a dashboard control.
    login: Option<String>,
    /// How the stored text was cut.
    cut: String,
    /// The columns only a result has.
    result: StepResultColumns,
}

/// The columns of a step row, as [`step_columns`] selects them.
fn read_step_columns(row: &Row<'_>) -> Result<StepColumns, ReadError> {
    let table = query("steps");
    Ok(StepColumns {
        text: row.get(3).map_err(&table)?,
        path: row.get(4).map_err(&table)?,
        tool: row.get(5).map_err(&table)?,
        detail: row.get(6).map_err(&table)?,
        action: row.get(7).map_err(&table)?,
        client: row.get(8).map_err(&table)?,
        login: row.get(9).map_err(&table)?,
        cut: row.get(10).map_err(&table)?,
        result: StepResultColumns {
            call: row.get(11).map_err(&table)?,
            outcome: row.get(12).map_err(&table)?,
            exit_code: row.get(13).map_err(&table)?,
            duration_ms: row.get(14).map_err(&table)?,
        },
    })
}

/// The call of a tool a step row stores: a call of the bus when `kind` says so. `others` are the columns such a step must
/// not have, in the order text, path, action, client, login.
fn decode_tool_call(
    here: &Row_,
    kind: StepKind,
    tool: Option<&str>,
    detail: Option<&str>,
    others: [&Option<String>; 5],
) -> Result<ActivityEvent, ReadError> {
    let [text, path, action, client, login] = others;
    all_absent(
        here,
        &[
            ("text", text),
            ("path", path),
            ("action", action),
            ("client", client),
            ("login", login),
        ],
    )?;
    let name = here.needed("tool", tool)?.to_owned();
    let detail = here.needed("detail", detail)?.to_owned();
    if matches!(kind, StepKind::BusCall) {
        Ok(ActivityEvent::BusCall {
            tool: name,
            arguments: detail,
        })
    } else {
        Ok(ActivityEvent::ToolCall { name, summary: detail })
    }
}

/// The event a step row stores, from the columns its kind has; a column it must not have is an error.
fn decode_event(here: &Row_, kind: StepKind, columns: StepColumns) -> Result<ActivityEvent, ReadError> {
    let StepColumns {
        text,
        path,
        tool,
        detail,
        action,
        client,
        login,
        result,
        ..
    } = columns;
    if !matches!(kind, StepKind::Result) {
        result.refuse_for(here)?;
    }
    let event = match kind {
        StepKind::Message | StepKind::Command | StepKind::Error | StepKind::Info => {
            let own = here.needed("text", text.as_deref())?.to_owned();
            all_absent(
                here,
                &[
                    ("path", &path),
                    ("tool", &tool),
                    ("detail", &detail),
                    ("action", &action),
                    ("client", &client),
                    ("login", &login),
                ],
            )?;
            match kind {
                StepKind::Message => ActivityEvent::Text(own),
                StepKind::Command => ActivityEvent::Command(own),
                StepKind::Error => ActivityEvent::Error(own),
                StepKind::Info
                | StepKind::FileEdit
                | StepKind::BusCall
                | StepKind::ToolCall
                | StepKind::Control
                | StepKind::Result => ActivityEvent::Info(own),
            }
        }
        StepKind::FileEdit => {
            all_absent(
                here,
                &[
                    ("text", &text),
                    ("tool", &tool),
                    ("detail", &detail),
                    ("action", &action),
                    ("client", &client),
                    ("login", &login),
                ],
            )?;
            ActivityEvent::FileEdit {
                path: here.needed("path", path.as_deref())?.to_owned(),
            }
        }
        StepKind::BusCall | StepKind::ToolCall => decode_tool_call(
            here,
            kind,
            tool.as_deref(),
            detail.as_deref(),
            [&text, &path, &action, &client, &login],
        )?,
        StepKind::Control => {
            all_absent(
                here,
                &[("text", &text), ("path", &path), ("tool", &tool), ("detail", &detail)],
            )?;
            decode_control(here, action.as_deref(), client.as_deref(), login.as_deref())?
        }
        StepKind::Result => {
            all_absent(
                here,
                &[
                    ("path", &path),
                    ("tool", &tool),
                    ("action", &action),
                    ("client", &client),
                    ("login", &login),
                ],
            )?;
            let label = here.needed("text", text.as_deref())?.to_owned();
            decode_result(here, label, detail, &result)?
        }
    };
    Ok(event)
}

fn decode_step(run: &RunId, row: &Row<'_>, b: Limit<'_>) -> Result<Stored<Step>, ReadError> {
    let table = query("steps");
    let number: i64 = row.get(0).map_err(&table)?;
    let here = Row_::of("steps", format!("{run} {number}"));
    let at: String = row.get(1).map_err(&table)?;
    let kind: String = row.get(2).map_err(&table)?;
    let columns = read_step_columns(row)?;
    let bytes = 64
        + at.len()
        + kind.len()
        + columns.text.as_ref().map_or(0, String::len)
        + columns.path.as_ref().map_or(0, String::len)
        + columns.tool.as_ref().map_or(0, String::len)
        + columns.detail.as_ref().map_or(0, String::len)
        + columns.action.as_ref().map_or(0, String::len)
        + columns.client.as_ref().map_or(0, String::len)
        + columns.login.as_ref().map_or(0, String::len)
        + columns.cut.len()
        + columns.result.outcome.as_ref().map_or(0, String::len);
    take(b, bytes)?;
    let cut = columns.cut.clone();
    let kind = here.value("kind", StepKind::from_str(&kind))?;
    let event = decode_event(&here, kind, columns)?;
    let number = here.value("n", u32::try_from(number))?;
    Ok(Stored {
        value: Step {
            run: run.clone(),
            number: NonZeroU32::new(number).ok_or_else(|| here.rule("n", "steps count from 1"))?,
            at: here.value("at", parse_time(&at))?,
            event,
        },
        cut: here.cut(&cut, STEP_CUTS)?,
    })
}

fn read_changes(
    snapshot: &Transaction<'_>,
    run: &RunId,
    b: Limit<'_>,
) -> Result<Option<Stored<RunChanges>>, ReadError> {
    let here = Row_::of("run_changes", run.as_str());
    let found = snapshot
        .query_row(
            "SELECT head_before, head_after FROM run_changes WHERE run = ?1",
            params![run.as_str()],
            |row| Ok((row.get::<_, Option<String>>(0)?, row.get::<_, Option<String>>(1)?)),
        )
        .optional()
        .map_err(query("run_changes"))?;
    let Some((before, after)) = found else {
        return Ok(None);
    };
    let head = |column: &'static str, text: Option<String>| -> Result<Option<CommitId>, ReadError> {
        text.as_deref()
            .map(|text| here.value(column, CommitId::from_str(text)))
            .transpose()
    };
    let (commits, cut) = read_commits(snapshot, run, b)?;
    let (files, uncommitted) = read_files(snapshot, run, b)?;
    Ok(Some(Stored {
        value: RunChanges {
            run: run.clone(),
            head_before: head("head_before", before)?,
            head_after: head("head_after", after)?,
            commits,
            files,
            uncommitted,
        },
        cut,
    }))
}

fn read_commits(snapshot: &Transaction<'_>, run: &RunId, b: Limit<'_>) -> Result<(Vec<CommitRecord>, Cut), ReadError> {
    check_sql(
        snapshot,
        "commits",
        "SELECT COALESCE(SUM(COALESCE(octet_length(hash), 0) + COALESCE(octet_length(subject), 0) \
         + COALESCE(octet_length(authored_at), 0) + COALESCE(octet_length(cut), 0)), 0) \
         FROM commits WHERE run = ?1",
        params![run.as_str()],
        b,
    )?;
    let mut statement = snapshot
        .prepare("SELECT n, hash, subject, authored_at, cut FROM commits WHERE run = ?1 ORDER BY n")
        .map_err(query("commits"))?;
    let mut rows = statement.query(params![run.as_str()]).map_err(query("commits"))?;
    let mut commits = Vec::new();
    let mut any_cut = false;
    while let Some(row) = rows.next().map_err(query("commits"))? {
        let number: i64 = row.get(0).map_err(query("commits"))?;
        let here = Row_::of("commits", format!("{run} {number}"));
        let hash: String = row.get(1).map_err(query("commits"))?;
        let subject: String = row.get(2).map_err(query("commits"))?;
        let authored: String = row.get(3).map_err(query("commits"))?;
        let cut: String = row.get(4).map_err(query("commits"))?;
        let bytes = 64 + hash.len() + subject.len() + authored.len() + cut.len();
        take(b, bytes)?;
        any_cut |= here.cut(&cut, COMMIT_CUTS)?.has("subject");
        commits.push(CommitRecord {
            id: here.value("hash", CommitId::from_str(&hash))?,
            subject,
            authored_at: here.value("authored_at", parse_time(&authored))?,
        });
    }
    let all = Cut::parse(if any_cut { "subject" } else { "" }, COMMIT_CUTS)
        .map_err(|source| Row_::of("commits", run.as_str()).problem("cut", source.into()))?;
    Ok((commits, all))
}

fn read_files(
    snapshot: &Transaction<'_>,
    run: &RunId,
    b: Limit<'_>,
) -> Result<(Vec<FileChange>, Vec<FileChange>), ReadError> {
    check_sql(
        snapshot,
        "changed_files",
        "SELECT COALESCE(SUM(COALESCE(octet_length(scope), 0) + COALESCE(octet_length(path), 0) \
         + COALESCE(octet_length(change), 0) + COALESCE(octet_length(renamed_from), 0)), 0) \
         FROM changed_files WHERE run = ?1",
        params![run.as_str()],
        b,
    )?;
    let mut statement = snapshot
        .prepare(
            "SELECT scope, path, change, renamed_from, is_binary, lines_added, lines_removed FROM changed_files \
             WHERE run = ?1 ORDER BY scope, path",
        )
        .map_err(query("changed_files"))?;
    let mut rows = statement.query(params![run.as_str()]).map_err(query("changed_files"))?;
    let (mut committed, mut uncommitted) = (Vec::new(), Vec::new());
    while let Some(row) = rows.next().map_err(query("changed_files"))? {
        let scope: String = row.get(0).map_err(query("changed_files"))?;
        let path: String = row.get(1).map_err(query("changed_files"))?;
        let here = Row_::of("changed_files", format!("{run} {path}"));
        let change: String = row.get(2).map_err(query("changed_files"))?;
        let from: Option<String> = row.get(3).map_err(query("changed_files"))?;
        let binary: bool = row.get(4).map_err(query("changed_files"))?;
        let bytes = 64 + scope.len() + path.len() + change.len() + from.as_ref().map_or(0, String::len);
        take(b, bytes)?;
        let added: Option<i64> = row.get(5).map_err(query("changed_files"))?;
        let removed: Option<i64> = row.get(6).map_err(query("changed_files"))?;
        let change = match here.value("change", ChangeKind::from_str(&change))? {
            ChangeKind::Added => Change::Added,
            ChangeKind::Deleted => Change::Deleted,
            ChangeKind::Modified => Change::Modified,
            ChangeKind::Renamed => Change::Renamed {
                from: here.value(
                    "renamed_from",
                    RepoPath::from_str(here.needed("renamed_from", from.as_deref())?),
                )?,
            },
        };
        if !matches!(change, Change::Renamed { .. }) {
            here.absent("renamed_from", from.as_ref())?;
        }
        let lines = if binary {
            here.absent("lines_added", added.as_ref())?;
            here.absent("lines_removed", removed.as_ref())?;
            Lines::Binary
        } else {
            let added = added.ok_or_else(|| here.rule("lines_added", "a text file has its lines counted"))?;
            let removed = removed.ok_or_else(|| here.rule("lines_removed", "a text file has its lines counted"))?;
            Lines::Text {
                added: count(&here, "lines_added", added)?,
                removed: count(&here, "lines_removed", removed)?,
            }
        };
        let file = FileChange {
            path: here.value("path", RepoPath::from_str(&path))?,
            change,
            lines,
        };
        match here.value("scope", agent_core::history::ChangeScope::from_str(&scope))? {
            agent_core::history::ChangeScope::Committed => committed.push(file),
            agent_core::history::ChangeScope::Uncommitted => uncommitted.push(file),
        }
    }
    Ok((committed, uncommitted))
}

/// Reads and validates daemon log entries selected by `sql` (with optional `param`).
fn read_daemon_logs(snapshot: &Transaction<'_>, sql: &str, param: Option<&str>) -> Result<Vec<LogEntry>, ReadError> {
    let table = "daemon_logs";
    if version_of(snapshot).map_err(query(table))? < DAEMON_LOGS_VERSION {
        return Ok(Vec::new());
    }
    let mut statement = snapshot.prepare(sql).map_err(query(table))?;
    let mut rows = match param {
        Some(key) => statement.query(params![key]),
        None => statement.query([]),
    }
    .map_err(query(table))?;
    let mut entries = Vec::new();
    while let Some(row) = rows.next().map_err(query(table))? {
        entries.push(decode_daemon_log(snapshot, row)?);
    }
    Ok(entries)
}

/// Decodes and validates one row of `daemon_logs` and its rounds in `daemon_log_rounds`.
fn decode_daemon_log(snapshot: &Transaction<'_>, row: &Row<'_>) -> Result<LogEntry, ReadError> {
    let table = "daemon_logs";
    let id: i64 = row.get(0).map_err(query(table))?;
    let here = Row_::of(table, id.to_string());
    if id < 1 {
        return Err(here.rule("id", "a daemon log id starts at 1"));
    }
    let first_at = here.value("first_at", parse_time(&row.get::<_, String>(1).map_err(query(table))?))?;
    let at = here.value("at", parse_time(&row.get::<_, String>(2).map_err(query(table))?))?;
    let level = here.value(
        "level",
        LogLevel::from_str(&row.get::<_, String>(3).map_err(query(table))?),
    )?;
    let module: String = row.get(4).map_err(query(table))?;
    if module.is_empty() {
        return Err(here.rule("module", "a daemon log module cannot be empty"));
    }
    let event = here.value(
        "event",
        LogEvent::from_str(&row.get::<_, String>(5).map_err(query(table))?),
    )?;
    let team = match row.get::<_, Option<String>>(6).map_err(query(table))? {
        Some(text) => Some(here.value("team", TeamId::from_str(&text))?),
        None => None,
    };
    let rounds = read_daemon_log_rounds(snapshot, id)?;
    let task = match row.get::<_, Option<String>>(7).map_err(query(table))? {
        Some(text) => Some(here.value("task", TaskId::from_str(&text))?),
        None => None,
    };
    let run = match row.get::<_, Option<String>>(8).map_err(query(table))? {
        Some(text) => Some(here.value("run", RunId::from_str(&text))?),
        None => None,
    };
    let message: String = row.get(9).map_err(query(table))?;
    let fields_text: String = row.get(10).map_err(query(table))?;
    let fields: BTreeMap<String, serde_json::Value> = here.value("fields", serde_json::from_str(&fields_text))?;
    let count_raw: i64 = row.get(11).map_err(query(table))?;
    let count_u64 = here.value("count", u64::try_from(count_raw))?;
    let count = NonZeroU64::new(count_u64).ok_or_else(|| here.rule("count", "a daemon log count starts at 1"))?;
    let cut: String = row.get(12).map_err(query(table))?;
    LogEntry::try_new(LogEntryParts {
        id,
        first_at,
        at,
        level,
        module,
        event,
        team,
        rounds,
        task,
        run,
        message,
        fields,
        count,
        cut,
    })
    .map_err(|err| match err {
        InvalidLogEntry::LevelMismatch { .. } => {
            here.rule("level", "the level does not match the event and its fields")
        }
        InvalidLogEntry::NonWarnRepeated { .. } => here.rule("count", "only warn entries may have count > 1"),
        InvalidLogEntry::FirstAfterLast { .. } => here.rule("first_at", "first_at cannot be after at"),
        InvalidLogEntry::RunWithoutTask { .. } => {
            here.rule("run", "a daemon log entry cannot name a run without a task")
        }
        InvalidLogEntry::RoundsWithoutTeam => here.rule("team", "a daemon log entry with rounds must name a team"),
        InvalidLogEntry::UnsortedRounds => Row_::of("daemon_log_rounds", id.to_string())
            .rule("round", "rounds must be strictly ascending without duplicates"),
        InvalidLogEntry::Cut(source) => here.problem("cut", ValueProblem::from(source)),
    })
}

/// Reads and validates the rounds in `daemon_log_rounds` for `log_id`.
fn read_daemon_log_rounds(snapshot: &Transaction<'_>, log_id: i64) -> Result<Vec<RoundId>, ReadError> {
    let table = "daemon_log_rounds";
    let mut statement = snapshot
        .prepare("SELECT position, round FROM daemon_log_rounds WHERE log = ?1 ORDER BY position ASC")
        .map_err(query(table))?;
    let mut rows = statement.query(params![log_id]).map_err(query(table))?;
    let mut rounds = Vec::new();
    let mut index = 0_usize;
    while let Some(row) = rows.next().map_err(query(table))? {
        index = index.saturating_add(1);
        let pos_raw: i64 = row.get(0).map_err(query(table))?;
        let here = Row_::of(table, format!("{log_id}/{pos_raw}"));
        let pos = position(&here, pos_raw)?;
        if pos.get() as usize != index {
            return Err(here.rule("position", "positions must count 1, 2, 3, ... without gaps"));
        }
        let round_text: String = row.get(1).map_err(query(table))?;
        rounds.push(here.value("round", RoundId::from_str(&round_text))?);
    }
    Ok(rounds)
}

/// The newest of `checkpoints` (oldest first) that `wanted` accepts and that keeps the worktree of `task`, else the
/// newest that `wanted` accepts: the account of the work is the round's, whoever held it.
fn newest_for(
    checkpoints: Vec<LastCheckpoint>,
    task: &TaskId,
    wanted: impl Fn(&LastCheckpoint) -> bool,
) -> Option<LastCheckpoint> {
    let mut accepted = checkpoints
        .into_iter()
        .filter(|found| wanted(found))
        .collect::<Vec<_>>();
    let own = accepted.iter().rposition(|found| found.task == *task);
    match own {
        Some(position) => Some(accepted.swap_remove(position)),
        None => accepted.pop(),
    }
}

/// Whether `found` keeps the work of an item: a worker's request, a review and an investigation are no holder's account of a
/// round.
fn is_an_item(found: &LastCheckpoint) -> bool {
    found.job == agent_core::history::CheckpointJob::Item
}

/// The checkpoints of `all` (oldest first) that tell the work: all but a change of holder and the end of a run that
/// keeps the snapshot and says what the task's last told checkpoint before it says, which changed nothing.
fn tells_the_work(all: &[LastCheckpoint]) -> Vec<LastCheckpoint> {
    use agent_core::history::CheckpointCause;
    let mut told: Vec<LastCheckpoint> = Vec::new();
    // The position in `told` of the last told checkpoint of each task: one pass, no search back.
    let mut last_of_task: HashMap<&TaskId, usize> = HashMap::new();
    for found in all {
        let unchanged = found.snapshot.is_some()
            && last_of_task
                .get(&found.task)
                .and_then(|position| told.get(*position))
                .is_some_and(|earlier| earlier.snapshot == found.snapshot && earlier.content == found.content);
        let adds_nothing =
            found.cause == CheckpointCause::HolderChanged || (found.cause == CheckpointCause::RunEnded && unchanged);
        if !adds_nothing {
            last_of_task.insert(&found.task, told.len());
            told.push(found.clone());
        }
    }
    told
}
