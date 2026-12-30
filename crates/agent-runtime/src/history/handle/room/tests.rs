//! The room commits complete redacted history before changing its bounded state copy.
use super::*;
use crate::history::{DEFAULT_QUEUE, HistoryDb, Reader, RecordKind, Setup, Store, TracingReporter, WriteError};
use agent_core::config::Secrets;
use agent_core::history::{Cut, MaxTextBytes, Record};
use agent_core::log::{LogEvent, LogLevel, LogRecord};
use agent_core::state::{RoomAuthor, RoomKind};
use serde_json::json;
use std::{collections::BTreeMap, sync::Arc};

fn entry(n: u16, text: &str) -> RoomEntry {
    RoomEntry {
        id: format!("M-{n}").parse().unwrap(),
        at: "2026-12-28T12:00:00Z".parse().unwrap(),
        from: RoomAuthor::Supervisor("alpha".parse().unwrap()),
        kind: RoomKind::Message,
        text: text.to_owned().try_into().unwrap(),
        to: None,
        reply_to: (n > 1).then(|| "M-1".parse().unwrap()),
    }
}
fn keep() -> NonZeroUsize {
    NonZeroUsize::new(20).unwrap()
}
fn setup() -> Setup {
    Setup {
        capacity: DEFAULT_QUEUE,
        reporter: Arc::new(TracingReporter),
    }
}

#[tokio::test]
async fn the_room_keeps_its_last_entries_and_the_history_all() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let started = History::start(HistoryDb::open(&path, MaxTextBytes::default()).unwrap(), setup()).unwrap();
    let mut state = State::new();
    let expected: Vec<_> = (1..=23).map(|n| entry(n, "Zażółć **hello**")).collect();
    for value in &expected {
        started
            .history
            .append_room(&mut state, value.clone(), keep())
            .await
            .unwrap();
    }
    let rows = Reader::open(&path).unwrap().daemon_logs().unwrap();
    assert_eq!(rows.len(), 23);
    for (row, value) in rows.iter().zip(&expected) {
        assert_eq!(row.event(), LogEvent::RoomPosted);
        assert_eq!(row.level(), LogLevel::Info);
        assert!(row.team().is_none() && row.task().is_none() && row.run().is_none());
        assert_eq!(row.message(), value.text.as_str());
        assert_eq!(row.fields(), &BTreeMap::from([("entry".to_owned(), json!(value))]));
    }
    assert_eq!(state.room(), &expected[3..]);
    started.writer.close().unwrap();
}
#[tokio::test]
async fn room_redacts_configured_and_runtime_credentials_before_state_and_history() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let secrets = Secrets::parse("github_token = 'abcdef'\n[agent_env]\nOVERLAP = 'cdefgh'", 0o600).unwrap();
    let started = History::start_with_secrets(
        HistoryDb::open(&path, MaxTextBytes::default()).unwrap(),
        setup(),
        secrets,
    )
    .unwrap();
    let runtime = crate::control_tokens::RuntimeSecrets::default();
    for value in ["owner-token-test", "supervisor-token-test"] {
        runtime.register(&agent_core::protocol::ControlToken::new(value.to_owned()));
    }
    started.history.use_runtime_secrets(runtime);
    let mut state = State::new();
    started
        .history
        .append_room(
            &mut state,
            entry(1, "αabcdefgh owner-token-test supervisor-token-test [REDACTED]"),
            keep(),
        )
        .await
        .unwrap();
    let expected = entry(1, "α*** *** *** [REDACTED]");
    assert_eq!(state.room(), std::slice::from_ref(&expected));
    let rows = Reader::open(&path).unwrap().daemon_logs().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].fields().get("entry"), Some(&json!(expected)));
    assert_eq!(rows[0].message(), expected.text.as_str());
    started.writer.close().unwrap();
}
#[tokio::test]
async fn room_history_keeps_a_complete_entry_even_with_a_smaller_log_text_limit() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let started = History::start(HistoryDb::open(&path, MaxTextBytes::new(32).unwrap()).unwrap(), setup()).unwrap();
    let mut state = State::new();
    let value = entry(1, &"é".repeat(8192));
    started
        .history
        .append_room(&mut state, value.clone(), keep())
        .await
        .unwrap();
    let rows = Reader::open(&path).unwrap().daemon_logs().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].fields().get("entry"), Some(&json!(value)));
    assert_eq!(rows[0].message(), value.text.as_str());
    assert_eq!(rows[0].cut(), &Cut::default());
    started.writer.close().unwrap();
}
#[tokio::test]
async fn unsafe_room_identity_or_marker_and_oversized_redaction_leave_no_entry() {
    for value in ["M-1", "supervisor:alpha", "***", "xx"] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.db");
        let secrets = Secrets::parse(&format!("github_token = '{value}'"), 0o600).unwrap();
        let started = History::start_with_secrets(
            HistoryDb::open(&path, MaxTextBytes::default()).unwrap(),
            setup(),
            secrets,
        )
        .unwrap();
        let mut state = State::new();
        let text = if value == "xx" {
            "xx!".repeat(5461)
        } else {
            "hello".to_owned()
        };
        let result = started.history.append_room(&mut state, entry(1, &text), keep()).await;
        if value == "xx" {
            assert!(matches!(result, Err(RoomAppendError::Text(InvalidRoomText))));
        } else {
            assert!(matches!(
                result,
                Err(RoomAppendError::History(PersistLogError::SecretIdentity))
            ));
        }
        assert_eq!(state.room(), []);
        assert_eq!(Reader::open(&path).unwrap().daemon_logs().unwrap(), []);
        started.writer.close().unwrap();
    }
}
/// A storage boundary refusing every log write.
struct RefusingStore;
impl Store for RefusingStore {
    fn write(&mut self, _records: &[Record]) -> Result<(), WriteError> {
        Ok(())
    }
    fn write_logs(&mut self, _records: &[LogRecord]) -> Result<(), WriteError> {
        Err(WriteError::Rule {
            record: RecordKind::Event,
            rule: "room write refused",
        })
    }
}
#[tokio::test]
async fn room_write_failure_and_missing_writer_leave_state_unchanged() {
    let started = History::start(RefusingStore, setup()).unwrap();
    let mut state = State::new();
    assert!(matches!(
        started.history.append_room(&mut state, entry(1, "hello"), keep()).await,
        Err(RoomAppendError::History(PersistLogError::Write(WriteError::Rule {
            record: RecordKind::Event,
            rule: "room write refused"
        })))
    ));
    assert_eq!(state.room(), []);
    started.writer.close().unwrap();
    for history in [started.history, History::disabled()] {
        assert!(matches!(
            history.append_room(&mut state, entry(1, "hello"), keep()).await,
            Err(RoomAppendError::History(PersistLogError::Unavailable))
        ));
        assert_eq!(state.room(), []);
    }
}
#[tokio::test]
async fn room_history_migrates_the_previous_database_without_losing_its_rows() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let old: Vec<_> = crate::history::schema::MIGRATIONS
        .iter()
        .copied()
        .filter(|migration| migration.version <= 102)
        .collect();
    let mut db = HistoryDb::open_with(&path, &old, MaxTextBytes::default()).unwrap();
    db.write_logs(&[LogRecord {
        at: "2026-12-28T11:00:00Z".parse().unwrap(),
        module: "agent::daemon".into(),
        event: LogEvent::DecisionTaken,
        team: None,
        task: None,
        message: "older history".into(),
        fields: BTreeMap::new(),
        cut: Cut::default(),
    }])
    .unwrap();
    drop(db);
    let before = Reader::open(&path).unwrap().daemon_logs().unwrap();
    let started = History::start(HistoryDb::open(&path, MaxTextBytes::default()).unwrap(), setup()).unwrap();
    let mut state = State::new();
    let value = entry(1, "hello");
    started
        .history
        .append_room(&mut state, value.clone(), keep())
        .await
        .unwrap();
    let after = Reader::open(&path).unwrap().daemon_logs().unwrap();
    assert_eq!(after.len(), 2);
    assert_eq!(after.first(), before.first());
    assert_eq!(after[1].event(), LogEvent::RoomPosted);
    assert_eq!(after[1].fields().get("entry"), Some(&json!(value)));
    let connection = rusqlite::Connection::open(&path).unwrap();
    let version: u32 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(
        version,
        crate::history::schema::MIGRATIONS.last().unwrap().version
    );
    let searched: i64 = connection
        .query_row(
            "SELECT count(*) FROM history_search WHERE history_search MATCH 'older'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(searched, 1);
    started.writer.close().unwrap();
}
#[tokio::test]
async fn room_refuses_a_credential_in_its_reply_identifier() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let secrets = Secrets::parse("github_token = 'M-2'", 0o600).unwrap();
    let started = History::start_with_secrets(
        HistoryDb::open(&path, MaxTextBytes::default()).unwrap(),
        setup(),
        secrets,
    )
    .unwrap();
    let mut state = State::new();
    let mut value = entry(1, "hello");
    value.reply_to = Some("M-2".parse().unwrap());
    let result = started.history.append_room(&mut state, value, keep()).await;
    assert!(matches!(
        result,
        Err(RoomAppendError::History(PersistLogError::SecretIdentity))
    ));
    assert_eq!(state.room(), []);
    assert_eq!(Reader::open(&path).unwrap().daemon_logs().unwrap(), []);
    started.writer.close().unwrap();
}

#[tokio::test]
async fn a_room_recipient_matching_a_secret_is_refused_before_persistence() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let secrets = Secrets::parse("github_token = 'alpha'", 0o600).unwrap();
    let started = History::start_with_secrets(
        HistoryDb::open(&path, MaxTextBytes::default()).unwrap(),
        setup(),
        secrets,
    )
    .unwrap();
    let mut state = State::new();
    let mut value = entry(1, "hello supervisors");
    value.from = RoomAuthor::Human { login: None };
    value.to = Some(agent_core::state::RoomRecipient::from(
        "alpha".parse::<agent_core::ids::SupervisorName>().unwrap(),
    ));
    let result = started.history.append_room(&mut state, value, keep()).await;
    assert!(matches!(
        result,
        Err(RoomAppendError::History(PersistLogError::SecretIdentity))
    ));
    assert_eq!(state.room(), &[]);
    assert_eq!(Reader::open(&path).unwrap().daemon_logs().unwrap().len(), 0);
    started.writer.close().unwrap();
}
