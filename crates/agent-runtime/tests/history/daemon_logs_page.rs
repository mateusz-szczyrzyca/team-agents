//! The page of the daemon log: `Reader::daemon_logs_page` returns the newest rows first, filtered by level and by text
//! and bounded by a cursor and a limit, all in one SQL statement.

use agent_core::history::MaxTextBytes;
use agent_core::log::LogEntry;
use agent_runtime::history::{HistoryDb, LogPageQuery, MinLevel, Reader};
use rusqlite::{Connection, params};

/// One row to insert: the ID, the level and event (which must agree, as the reader checks), the module, the team and
/// task columns and the message.
struct Row {
    /// The primary key of the row.
    id: i64,
    /// The stored `level` column; it is the level of `event`.
    level: &'static str,
    /// The stored `event` column.
    event: &'static str,
    /// The stored `module` column.
    module: &'static str,
    /// The stored `team` column, when the row has a team.
    team: Option<&'static str>,
    /// The stored `task` column, when the row has a task.
    task: Option<&'static str>,
    /// The stored `message` column.
    message: &'static str,
}

/// The team the rows of the fixture belong to.
const TEAM: &str = "team-20261115-090000-log1";

/// The task of the row that carries one.
const TASK: &str = "task-20261115-090000-cld1";

/// A history with the given rows, opened for reading.
fn history(rows: &[Row]) -> Result<(tempfile::TempDir, Reader), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("history.db");
    drop(HistoryDb::open(&path, MaxTextBytes::default())?);
    let raw = Connection::open(&path)?;
    for row in rows {
        raw.execute(
            "INSERT INTO daemon_logs (id, first_at, at, level, module, event, team, task, message, fields, count, cut) \
             VALUES (?1, '2026-12-02T07:00:00Z', '2026-12-02T07:00:00Z', ?2, ?3, ?4, ?5, ?6, ?7, '{}', 1, '')",
            params![
                row.id,
                row.level,
                row.module,
                row.event,
                row.team,
                row.task,
                row.message
            ],
        )?;
    }
    drop(raw);
    let reader = Reader::open(&path)?;
    Ok((dir, reader))
}

/// The fixture: six rows of four levels, with a message holding `%`, `_` and upper-case ASCII.
fn rows() -> Vec<Row> {
    vec![
        Row {
            id: 1,
            level: "info",
            event: "run_started",
            module: "agent::daemon",
            team: None,
            task: None,
            message: "a run is started",
        },
        Row {
            id: 2,
            level: "warn",
            event: "cli_output_unreadable",
            module: "agent::daemon",
            team: Some(TEAM),
            task: None,
            message: "unreadable CLI output: Not JSON",
        },
        Row {
            id: 3,
            level: "error",
            event: "state_save_failed",
            module: "agent::state",
            team: None,
            task: Some(TASK),
            message: "cannot save state",
        },
        Row {
            id: 4,
            level: "info",
            event: "run_started",
            module: "agent::daemon",
            team: None,
            task: None,
            message: "100% done",
        },
        Row {
            id: 5,
            level: "info",
            event: "run_started",
            module: "agent::daemon",
            team: None,
            task: None,
            message: "100x done e-c",
        },
        Row {
            id: 6,
            level: "debug",
            event: "decision_taken",
            module: "agent::daemon",
            team: None,
            task: None,
            message: "snake_case decision",
        },
    ]
}

/// A query for every row of `min_level` that matches `text`, from `before`, at most `limit` rows.
fn query(min_level: MinLevel, text: Option<&str>, before: Option<i64>, limit: u32) -> LogPageQuery {
    LogPageQuery {
        before,
        min_level,
        text: text.map(str::to_owned),
        limit,
    }
}

/// The IDs of `entries`, in the order given.
fn ids(entries: &[LogEntry]) -> Vec<i64> {
    entries.iter().map(LogEntry::id).collect()
}

#[test]
fn rows_come_newest_first() -> Result<(), Box<dyn std::error::Error>> {
    let (_dir, reader) = history(&rows())?;

    let page = reader.daemon_logs_page(&query(MinLevel::All, None, None, 10))?;

    assert_eq!(ids(&page), [6, 5, 4, 3, 2, 1]);
    Ok(())
}

#[test]
fn each_minimum_level_keeps_its_levels() -> Result<(), Box<dyn std::error::Error>> {
    let (_dir, reader) = history(&rows())?;

    let warn = reader.daemon_logs_page(&query(MinLevel::Warn, None, None, 10))?;
    let info = reader.daemon_logs_page(&query(MinLevel::Info, None, None, 10))?;
    let all = reader.daemon_logs_page(&query(MinLevel::All, None, None, 10))?;

    assert_eq!(ids(&warn), [3, 2]);
    assert_eq!(ids(&info), [5, 4, 3, 2, 1]);
    assert_eq!(ids(&all), [6, 5, 4, 3, 2, 1]);
    Ok(())
}

#[test]
fn text_matches_the_message_the_event_and_the_task_ignoring_ascii_case() -> Result<(), Box<dyn std::error::Error>> {
    let (_dir, reader) = history(&rows())?;

    let message = reader.daemon_logs_page(&query(MinLevel::All, Some("json"), None, 10))?;
    let event = reader.daemon_logs_page(&query(MinLevel::All, Some("STATE_save"), None, 10))?;
    let task = reader.daemon_logs_page(&query(MinLevel::All, Some("cld1"), None, 10))?;

    assert_eq!(ids(&message), [2]);
    assert_eq!(ids(&event), [3]);
    assert_eq!(ids(&task), [3]);
    Ok(())
}

#[test]
fn a_percent_sign_or_an_underscore_in_the_text_is_a_literal() -> Result<(), Box<dyn std::error::Error>> {
    let (_dir, reader) = history(&rows())?;

    let percent = reader.daemon_logs_page(&query(MinLevel::All, Some("%"), None, 10))?;
    let underscore = reader.daemon_logs_page(&query(MinLevel::All, Some("e_c"), None, 10))?;

    assert_eq!(ids(&percent), [4]);
    assert_eq!(ids(&underscore), [6]);
    Ok(())
}

#[test]
fn a_page_starts_before_the_cursor_without_overlap() -> Result<(), Box<dyn std::error::Error>> {
    let (_dir, reader) = history(&rows())?;

    let first = reader.daemon_logs_page(&query(MinLevel::All, None, None, 2))?;
    let second = reader.daemon_logs_page(&query(MinLevel::All, None, Some(5), 2))?;
    let third = reader.daemon_logs_page(&query(MinLevel::All, None, Some(3), 2))?;

    assert_eq!(ids(&first), [6, 5]);
    assert_eq!(ids(&second), [4, 3]);
    assert_eq!(ids(&third), [2, 1]);
    Ok(())
}

#[test]
fn a_history_older_than_the_daemon_log_gives_no_rows() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("history.db");
    drop(HistoryDb::open(&path, MaxTextBytes::default())?);
    let raw = Connection::open(&path)?;
    raw.execute(
        "INSERT INTO daemon_logs (id, first_at, at, level, module, event, message, fields, count, cut) \
         VALUES (1, '2026-12-02T07:00:00Z', '2026-12-02T07:00:00Z', 'info', 'agent::daemon', 'run_started', 'kept', '{}', 1, '')",
        [],
    )?;
    let reader = Reader::open(&path)?;
    let current = reader.daemon_logs_page(&query(MinLevel::All, None, None, 10))?;
    assert_eq!(ids(&current), [1]);
    raw.execute_batch("PRAGMA user_version = 3")?;
    drop(raw);
    let older = Reader::open(&path)?;

    let page = older.daemon_logs_page(&query(MinLevel::All, None, None, 10))?;

    assert_eq!(ids(&page), Vec::<i64>::new());
    Ok(())
}
