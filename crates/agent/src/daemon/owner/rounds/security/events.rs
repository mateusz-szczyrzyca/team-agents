//! The daemon's own log of a security check that starts: the event, its level and its scope, read back from
//! `history.db` after the launch that causes it.

use std::collections::BTreeSet;
use std::sync::Arc;

use agent_core::config::Secrets;
use agent_core::history::MaxTextBytes;
use agent_core::ids::RoundId;
use agent_core::log::{LogEntry, LogEvent, LogLevel};
use agent_runtime::clock::SharedClock;
use agent_runtime::history::{DEFAULT_QUEUE, History, HistoryDb, HistoryLayer, Problem, Reader, Reporter, Setup};
use tracing::instrument::WithSubscriber;
use tracing_subscriber::layer::SubscriberExt;

use super::*;

/// The name of the event of a security check that starts.
const STARTED: &str = "security_check_started";

/// The round the approved item of the fixture belongs to.
const ROUND: &str = "round-20261219-090000-test";

/// The item the fixture approves.
const ITEM: &str = "1.1";

/// A reporter that says nothing: this test reads the rows.
#[derive(Debug)]
struct SilentReporter;

impl Reporter for SilentReporter {
    fn report(&self, _problem: &Problem) {}
}

/// The text of the field `name` of `row`.
fn field<'a>(row: &'a LogEntry, name: &str) -> &'a str {
    row.fields()
        .get(name)
        .and_then(serde_json::Value::as_str)
        .unwrap_or_else(|| panic!("the row has no text field {name}: {row:?}"))
}

/// Records the daemon's log of a security check that starts, in `observed`.
///
/// The launch of the check is the cause of the event: the approved item of the fixture is checked by an investigator,
/// and the row of the event says which team, round, task, agent, pull request and commit the check is about.
pub(in crate::daemon::owner::rounds) async fn record_security_check_events(observed: &mut BTreeSet<LogEvent>) {
    let daemon = approved("always");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let started = History::start(
        HistoryDb::open(&path, MaxTextBytes::default()).unwrap(),
        Setup {
            reporter: Arc::new(SilentReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    let layer = HistoryLayer::new(
        LogLevel::Info,
        SharedClock::new(daemon.clock.clone()),
        Secrets::default(),
        Some(started.history.clone()),
    );
    let dispatch: tracing::Dispatch = tracing_subscriber::registry().with(layer).into();

    async {
        owner
            .ask_security_checks(&team_id(0), &mut Look::default())
            .await
            .unwrap();
    }
    .with_subscriber(dispatch)
    .await;
    started.writer.close().unwrap();

    let logs = Reader::open(&path).unwrap().daemon_logs().unwrap();
    let row = logs
        .iter()
        .find(|entry| entry.event().as_str() == STARTED)
        .unwrap_or_else(|| panic!("no {STARTED} row in {logs:#?}"));
    let team = owner.parts.state.team(&team_id(0)).unwrap();
    let check = team.item(ITEM.parse().unwrap()).unwrap().security.as_ref().unwrap();
    let round: RoundId = ROUND.parse().unwrap();
    assert_eq!(row.level(), LogLevel::Info, "{row:?}");
    assert_eq!(row.team(), Some(&team_id(0)), "{row:?}");
    assert_eq!(row.rounds(), std::slice::from_ref(&round), "{row:?}");
    assert_eq!(row.task(), check.task.as_ref(), "{row:?}");
    assert_eq!(field(row, "agent"), check.agent.as_ref().unwrap().as_str(), "{row:?}");
    assert_eq!(row.fields().get("pr"), Some(&serde_json::json!("1")), "{row:?}");
    assert_eq!(field(row, "tip"), check.tip.as_str(), "{row:?}");
    observed.insert(row.event());
}

#[tokio::test]
async fn starting_a_security_check_logs_its_scope() {
    let mut observed = BTreeSet::new();
    record_security_check_events(&mut observed).await;
    assert_eq!(observed.len(), 1, "{observed:?}");
}

/// The name of the event of a security check that is skipped.
const SKIPPED: &str = "security_check_skipped";

/// The event of a security checker's verdict, as the history keeps it.
const ENDED: &str = "security_check_ended";

/// Records the daemon's log of a security check that is skipped, in `observed`.
///
/// The paths mode skips the approved item of the fixture: its diff changes a file no configured path names, and the
/// row of the event says which team, round, pull request and commit the skip is about.
pub(in crate::daemon::owner::rounds) async fn record_security_check_skipped_events(observed: &mut BTreeSet<LogEvent>) {
    let daemon = approved("paths");
    change_on_approved_branch(&daemon, "docs/notes.md");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let started = History::start(
        HistoryDb::open(&path, MaxTextBytes::default()).unwrap(),
        Setup {
            reporter: Arc::new(SilentReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    let layer = HistoryLayer::new(
        LogLevel::Info,
        SharedClock::new(daemon.clock.clone()),
        Secrets::default(),
        Some(started.history.clone()),
    );
    let dispatch: tracing::Dispatch = tracing_subscriber::registry().with(layer).into();

    async {
        owner
            .ask_security_checks(&team_id(0), &mut Look::default())
            .await
            .unwrap();
    }
    .with_subscriber(dispatch)
    .await;
    started.writer.close().unwrap();

    let logs = Reader::open(&path).unwrap().daemon_logs().unwrap();
    let row = logs
        .iter()
        .find(|entry| entry.event().as_str() == SKIPPED)
        .unwrap_or_else(|| panic!("no {SKIPPED} row in {logs:#?}"));
    let team = owner.parts.state.team(&team_id(0)).unwrap();
    let check = team.item(ITEM.parse().unwrap()).unwrap().security.as_ref().unwrap();
    let round: RoundId = ROUND.parse().unwrap();
    assert_eq!(row.level(), LogLevel::Info, "{row:?}");
    assert_eq!(row.team(), Some(&team_id(0)), "{row:?}");
    assert_eq!(row.rounds(), std::slice::from_ref(&round), "{row:?}");
    assert_eq!(row.task(), None, "{row:?}");
    assert_eq!(row.fields().get("pr"), Some(&serde_json::json!("1")), "{row:?}");
    assert_eq!(field(row, "tip"), check.tip.as_str(), "{row:?}");
    observed.insert(row.event());
}

#[tokio::test]
async fn skipping_a_security_check_logs_its_scope() {
    let mut observed = BTreeSet::new();
    record_security_check_skipped_events(&mut observed).await;
    assert_eq!(observed.len(), 1, "{observed:?}");
}

/// Records the event of a security checker's verdict: a pass is read, and the row is the one `security_check_ended`.
pub(in crate::daemon::owner::rounds) async fn record_security_check_ended_events(observed: &mut BTreeSet<LogEvent>) {
    let (mut owner, _sinks, _tip) = super::running_check().await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let started = History::start(
        HistoryDb::open(&path, MaxTextBytes::default()).unwrap(),
        Setup {
            reporter: Arc::new(SilentReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    let layer = HistoryLayer::new(
        LogLevel::Info,
        SharedClock::new(owner.parts.clock.clone()),
        Secrets::default(),
        Some(started.history.clone()),
    );
    let dispatch: tracing::Dispatch = tracing_subscriber::registry().with(layer).into();

    async {
        let located = owner.locate(&task(20)).unwrap();
        owner
            .security_ended(&task(20), &located, Some("SECURITY VERDICT: PASS\n"))
            .await
            .unwrap();
    }
    .with_subscriber(dispatch)
    .await;
    started.writer.close().unwrap();

    let logs = Reader::open(&path).unwrap().daemon_logs().unwrap();
    let row = logs
        .iter()
        .find(|entry| entry.event().as_str() == ENDED)
        .unwrap_or_else(|| panic!("no {ENDED} row in {logs:#?}"));
    assert_eq!(row.level(), LogLevel::Info, "{row:?}");
    assert_eq!(row.team(), Some(&team_id(0)), "{row:?}");
    assert_eq!(field(row, "verdict"), "pass", "{row:?}");
    observed.insert(row.event());
}

#[tokio::test]
async fn a_security_check_ended_carries_its_fields() {
    const BLOCK: &str =
        "SECURITY VERDICT: BLOCK\n\nFINDING S1 [T2] crates/agent/src/x.rs:12\nthe token is logged\n\nSTATUS: DONE\n";
    let (mut owner, _sinks, _tip) = super::running_check().await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let started = History::start(
        HistoryDb::open(&path, MaxTextBytes::default()).unwrap(),
        Setup {
            reporter: Arc::new(SilentReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    let layer = HistoryLayer::new(
        LogLevel::Info,
        SharedClock::new(owner.parts.clock.clone()),
        Secrets::default(),
        Some(started.history.clone()),
    );
    let dispatch: tracing::Dispatch = tracing_subscriber::registry().with(layer).into();

    async {
        let located = owner.locate(&task(20)).unwrap();
        owner.security_ended(&task(20), &located, Some(BLOCK)).await.unwrap();
    }
    .with_subscriber(dispatch)
    .await;
    started.writer.close().unwrap();

    let logs = Reader::open(&path).unwrap().daemon_logs().unwrap();
    let row = logs
        .iter()
        .find(|entry| entry.event().as_str() == ENDED)
        .unwrap_or_else(|| panic!("no {ENDED} row in {logs:#?}"));
    let team = owner.parts.state.team(&team_id(0)).unwrap();
    let check = team.item(ITEM.parse().unwrap()).unwrap().security.as_ref().unwrap();
    let round: RoundId = ROUND.parse().unwrap();
    assert_eq!(row.rounds(), std::slice::from_ref(&round), "{row:?}");
    assert_eq!(row.task(), check.task.as_ref(), "{row:?}");
    assert_eq!(field(row, "agent"), check.agent.as_ref().unwrap().as_str(), "{row:?}");
    assert_eq!(row.fields().get("pr"), Some(&serde_json::json!("1")), "{row:?}");
    assert_eq!(field(row, "tip"), check.tip.as_str(), "{row:?}");
    assert_eq!(field(row, "verdict"), "block", "{row:?}");
    assert_eq!(row.fields().get("findings"), Some(&serde_json::json!(1)), "{row:?}");
}

#[tokio::test]
async fn an_ask_human_report_logs_its_findings_count() {
    const ASK: &str =
        "SECURITY VERDICT: ASK HUMAN\n\nFINDING S1 [T1] crates/agent/src/x.rs:3\nunclear\n\nSTATUS: DONE\n";
    let (mut owner, _sinks, _tip) = super::running_check().await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let started = History::start(
        HistoryDb::open(&path, MaxTextBytes::default()).unwrap(),
        Setup {
            reporter: Arc::new(SilentReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    let layer = HistoryLayer::new(
        LogLevel::Info,
        SharedClock::new(owner.parts.clock.clone()),
        Secrets::default(),
        Some(started.history.clone()),
    );
    let dispatch: tracing::Dispatch = tracing_subscriber::registry().with(layer).into();

    async {
        let located = owner.locate(&task(20)).unwrap();
        owner.security_ended(&task(20), &located, Some(ASK)).await.unwrap();
    }
    .with_subscriber(dispatch)
    .await;
    started.writer.close().unwrap();

    let logs = Reader::open(&path).unwrap().daemon_logs().unwrap();
    let rows: Vec<_> = logs.iter().filter(|entry| entry.event().as_str() == ENDED).collect();
    assert_eq!(rows.len(), 1, "one {ENDED} row: {rows:#?}");
    let row = rows[0];
    assert_eq!(field(row, "verdict"), "ask_human", "{row:?}");
    assert_eq!(row.fields().get("findings"), Some(&serde_json::json!(1)), "{row:?}");
}

#[tokio::test]
async fn a_block_at_the_fix_pass_limit_logs_one_security_check_ended() {
    let (mut owner, _sinks, _tip) = super::running_check_with("[review]\nfix_passes = 0").await;
    super::start_ledger(&mut owner);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let started = History::start(
        HistoryDb::open(&path, MaxTextBytes::default()).unwrap(),
        Setup {
            reporter: Arc::new(SilentReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    let layer = HistoryLayer::new(
        LogLevel::Info,
        SharedClock::new(owner.parts.clock.clone()),
        Secrets::default(),
        Some(started.history.clone()),
    );
    let dispatch: tracing::Dispatch = tracing_subscriber::registry().with(layer).into();

    async {
        let located = owner.locate(&task(20)).unwrap();
        owner
            .security_ended(&task(20), &located, Some(super::BLOCK_REPORT))
            .await
            .unwrap();
    }
    .with_subscriber(dispatch)
    .await;
    started.writer.close().unwrap();

    let logs = Reader::open(&path).unwrap().daemon_logs().unwrap();
    let rows: Vec<_> = logs.iter().filter(|entry| entry.event().as_str() == ENDED).collect();
    assert_eq!(rows.len(), 1, "one {ENDED} row: {rows:#?}");
    let row = rows[0];
    assert_eq!(field(row, "verdict"), "block", "{row:?}");
    assert_eq!(row.fields().get("findings"), Some(&serde_json::json!(1)), "{row:?}");
}
