//! `Reader::daemon_logs_page`: the daemon log cut in SQL into pages, newest first, by level, text and position.

use std::collections::BTreeMap;

use agent_core::history::Cut;
use agent_core::log::{LogEvent, LogRecord, LogTaskScope, LogTeamScope};
use agent_runtime::history::schema::MIGRATIONS;
use agent_runtime::history::{HistoryDb, LogPageQuery, MinLevel, Reader, Store};

use super::support::{at, complete, database, roomy};

/// The team of the rows that have one.
const TEAM: &str = "team-20260413-090000-aaa1";
/// The task of the rows that have one.
const TASK: &str = "task-20260413-090100-ccc3";

/// A row to write: its event, module and message, and whether it belongs to the team and the task.
fn row(event: LogEvent, module: &str, message: &str, scoped: bool) -> LogRecord {
    LogRecord {
        at: at(10, 0),
        module: module.to_owned(),
        event,
        team: scoped.then(|| LogTeamScope::new(TEAM.parse().unwrap(), Vec::new())),
        task: scoped.then(|| LogTaskScope::new(TASK.parse().unwrap(), None)),
        message: message.to_owned(),
        fields: BTreeMap::new(),
        cut: Cut::default(),
    }
}

/// A history that holds `records`, written one by one so that their IDs count up from 1.
fn history_of(records: &[LogRecord]) -> (tempfile::TempDir, Reader) {
    let (dir, path, mut db) = database();
    for record in records {
        db.write_logs(std::slice::from_ref(record)).unwrap();
    }
    drop(db);
    let reader = Reader::open(&path).unwrap();
    (dir, reader)
}

/// `n` information rows with distinct messages.
fn infos(n: usize) -> Vec<LogRecord> {
    (1..=n)
        .map(|i| row(LogEvent::RunStarted, "agent::daemon", &format!("row {i}"), false))
        .collect()
}

/// A query for the newest `limit` entries of every level.
fn newest(limit: u32) -> LogPageQuery {
    LogPageQuery {
        before: None,
        min_level: MinLevel::All,
        text: None,
        limit,
    }
}

/// The IDs of `entries`, in the order they came.
fn ids(entries: &[agent_core::log::LogEntry]) -> Vec<i64> {
    entries.iter().map(agent_core::log::LogEntry::id).collect()
}

#[test]
fn a_page_holds_the_newest_entries_first_and_no_more_than_the_limit() {
    let (_dir, reader) = history_of(&infos(5));

    let page = reader.daemon_logs_page(&newest(3)).unwrap();

    assert_eq!(ids(&page), vec![5, 4, 3]);
    assert_eq!(page[0].message(), "row 5");
}

#[test]
fn min_level_keeps_the_levels_at_or_above_it() {
    let (_dir, reader) = history_of(&[
        row(LogEvent::DecisionTaken, "agent::daemon", "debug row", false),
        row(LogEvent::RunStarted, "agent::daemon", "info row", false),
        row(LogEvent::BusDown, "agent::daemon", "warn row", false),
        row(LogEvent::StateSaveFailed, "agent::daemon", "error row", false),
    ]);
    let with = |min_level| LogPageQuery {
        min_level,
        ..newest(100)
    };

    assert_eq!(
        ids(&reader.daemon_logs_page(&with(MinLevel::Warn)).unwrap()),
        vec![4, 3]
    );
    assert_eq!(
        ids(&reader.daemon_logs_page(&with(MinLevel::Info)).unwrap()),
        vec![4, 3, 2]
    );
    assert_eq!(
        ids(&reader.daemon_logs_page(&with(MinLevel::All)).unwrap()),
        vec![4, 3, 2, 1]
    );
}

#[test]
fn text_matches_the_message_the_event_the_module_the_team_and_the_task_without_regard_to_ascii_case() {
    let (_dir, reader) = history_of(&[
        row(LogEvent::RunStarted, "agent::daemon", "Disk Almost FULL", false),
        row(LogEvent::BusDown, "agent::bus", "plain", false),
        row(LogEvent::RunStarted, "agent::daemon", "scoped", true),
        row(LogEvent::RunStarted, "agent::daemon", "naïve ÉCOLE", false),
    ]);
    let found = |text: &str| {
        let query = LogPageQuery {
            text: Some(text.to_owned()),
            ..newest(100)
        };
        ids(&reader.daemon_logs_page(&query).unwrap())
    };

    assert_eq!(found("disk almost full"), vec![1], "message");
    assert_eq!(found("BUS_DOWN"), vec![2], "event");
    assert_eq!(found("AGENT::BUS"), vec![2], "module");
    assert_eq!(found("090000-AAA1"), vec![3], "team");
    assert_eq!(found("090100-ccc3"), vec![3], "task");
    assert_eq!(found("naïve"), vec![4], "non-ASCII text");
    assert_eq!(found("nothing like this"), Vec::<i64>::new());
}

#[test]
fn the_characters_of_like_in_the_text_match_only_themselves() {
    let (_dir, reader) = history_of(&[
        row(LogEvent::RunStarted, "agent::daemon", "100% done", false),
        row(LogEvent::RunStarted, "agent::daemon", "100 done", false),
        row(LogEvent::RunStarted, "agent::daemon", "a_b", false),
        row(LogEvent::RunStarted, "agent::daemon", "axb", false),
        row(LogEvent::RunStarted, "agent::daemon", r"c\d", false),
        row(LogEvent::RunStarted, "agent::daemon", "cd", false),
    ]);
    let found = |text: &str| {
        let query = LogPageQuery {
            text: Some(text.to_owned()),
            ..newest(100)
        };
        ids(&reader.daemon_logs_page(&query).unwrap())
    };

    assert_eq!(found("%"), vec![1]);
    assert_eq!(found("100%"), vec![1]);
    assert_eq!(found("a_b"), vec![3]);
    assert_eq!(found(r"c\d"), vec![5]);
}

#[test]
fn before_pages_the_log_without_overlap_or_gap() {
    let (_dir, reader) = history_of(&infos(7));
    let mut seen = Vec::new();
    let mut before = None;

    loop {
        let page = reader.daemon_logs_page(&LogPageQuery { before, ..newest(3) }).unwrap();
        let Some(last) = page.last() else { break };
        before = Some(last.id());
        seen.push(ids(&page));
    }

    assert_eq!(seen, vec![vec![7, 6, 5], vec![4, 3, 2], vec![1]]);
}

#[test]
fn the_filters_and_the_page_apply_together() {
    let (_dir, reader) = history_of(&[
        row(LogEvent::BusDown, "agent::daemon", "needle one", false),
        row(LogEvent::RunStarted, "agent::daemon", "needle info", false),
        row(LogEvent::BusDown, "agent::daemon", "needle two", false),
        row(LogEvent::BusDown, "agent::daemon", "hay", false),
        row(LogEvent::BusDown, "agent::daemon", "needle three", false),
    ]);

    let page = reader
        .daemon_logs_page(&LogPageQuery {
            before: Some(5),
            min_level: MinLevel::Warn,
            text: Some("needle".to_owned()),
            limit: 2,
        })
        .unwrap();

    assert_eq!(ids(&page), vec![3, 1]);
}

#[test]
fn a_history_of_version_three_has_no_log_and_gives_an_empty_page() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let mut old_db = HistoryDb::open_with(&path, &MIGRATIONS[..3], roomy()).unwrap();
    for record in complete(3).records() {
        old_db.write(&[record]).unwrap();
    }
    drop(old_db);

    let page = Reader::open(&path).unwrap().daemon_logs_page(&newest(10)).unwrap();

    assert_eq!(page, Vec::new());
}
