//! Integration tests for the daemon's own log (`daemon_logs` and `daemon_log_rounds` in `history.db`, `HistoryLayer`,
//! span scopes, identical-warning coalescing, idle-tick silence, `stderr` fallback when `history.db` is unwritable, and
//! coverage of every [`LogEvent`] variant).

#[path = "daemon_log/room.rs"]
mod room;

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_core::config::Secrets;
use agent_core::history::MaxTextBytes;
use agent_core::ids::{RoundId, RunId, TaskId, TeamId};
use agent_core::log::{LogEvent, LogLevel};
use agent_core::protocol::{Client, Command, Reply, StatusRequest, Target};
use agent_core::protocol::{Request, RequestId};
use agent_core::state::{Completion, ItemPhase, MergeMode};
use agent_runtime::clock::SharedClock;
use agent_runtime::history::{
    DEFAULT_QUEUE, History, HistoryDb, HistoryLayer, Problem, Reader, Reporter, Setup, install_panic_hook,
    log_decision, log_outside_call,
};
use agent_runtime::store::StoreError;
use serde_json::json;
use tracing::Instrument;
use tracing::instrument::WithSubscriber;
use tracing_subscriber::Layer;
use tracing_subscriber::layer::{Context, SubscriberExt};
use tracing_subscriber::registry::LookupSpan;

use super::rig::{ONE, Rig, investigator, normal};
use crate::daemon::access::AccessGate;
use crate::daemon::owner::fixture::{Daemon, pair_state};
use crate::daemon::owner::{Message, OwnerError};
use crate::fixtures::{at, solo_state, task, team_id};

/// Silent reporter for tests that inspect `daemon_logs` or `stderr` directly.
#[derive(Debug)]
struct SilentReporter;

impl Reporter for SilentReporter {
    fn report(&self, _problem: &Problem) {}
}

/// Records the span names around owner events for request instrumentation tests.
#[derive(Clone, Default)]
struct OwnerScopes(Arc<Mutex<Vec<Vec<String>>>>);

impl<S> Layer<S> for OwnerScopes
where
    S: tracing::Subscriber + for<'lookup> LookupSpan<'lookup>,
{
    fn on_event(&self, event: &tracing::Event<'_>, context: Context<'_, S>) {
        if event.metadata().target() != "agent::daemon::owner" {
            return;
        }
        let spans = context
            .event_scope(event)
            .into_iter()
            .flatten()
            .map(|span| span.name().to_owned())
            .collect();
        self.0.lock().unwrap().push(spans);
    }
}

#[tokio::test]
async fn malformed_cli_line_leaves_cli_output_unreadable_warn_row_and_debug_assignment_logs_decision_taken() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "script:badline"),
            investigator("inv-r1", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-r2", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        5,
        false,
    )
    .await;

    let mut cfg = std::fs::read_to_string(rig.home.config_file()).unwrap();
    cfg.push_str("\n[log]\nlevel = \"debug\"\n");
    std::fs::write(rig.home.config_file(), cfg).unwrap();

    let scripts = rig.home.root().join("fake-scripts");
    std::fs::create_dir_all(&scripts).unwrap();
    std::fs::write(
        scripts.join("badline.sh"),
        r"set -eu
printf 'not-valid-json-line-from-cli\n'
printf 'implemented feature\n' > work.txt
git add work.txt
git -c user.name=Fake -c user.email=fake@example.com -c commit.gpgsign=false commit -qm 'Implement item 1.1'
",
    )
    .unwrap();

    rig.start().await;
    rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let state = rig
        .item_where("1.1", "merged", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    assert!(matches!(
        state.teams()[0].item("1.1".parse().unwrap()).unwrap().phase(),
        ItemPhase::Done {
            completion: Completion::Merged { .. }
        }
    ));
    rig.stop().await.unwrap();

    let team = state.teams()[0].id().clone();
    let round = state.teams()[0].rounds()[0].id().clone();
    let author_member = &state.teams()[0].crew().roster()[0].1;
    let author_task = author_member.task().clone();
    let author_run = author_member.runs()[0].id().clone();

    let reader = Reader::open(&rig.home.history_file()).unwrap();
    let logs = reader.daemon_logs().unwrap();

    // A1 part 1: malformed CLI line leaves a `warn` row (`cli_output_unreadable`) with team, round, task, and run.
    let unreadable = logs
        .iter()
        .find(|row| row.event() == LogEvent::CliOutputUnreadable)
        .expect("expected cli_output_unreadable row in daemon_logs");
    assert_eq!(unreadable.level(), LogLevel::Warn);
    assert_eq!(unreadable.team(), Some(&team));
    assert_eq!(unreadable.rounds(), std::slice::from_ref(&round));
    assert_eq!(unreadable.task(), Some(&author_task));
    assert_eq!(unreadable.run(), Some(&author_run));

    // A1 part 2: with `[log] level = "debug"`, item assignment is a `decision_taken` row with its input and result.
    let assignment = logs
        .iter()
        .find(|row| {
            row.event() == LogEvent::DecisionTaken
                && row.fields().get("decision").and_then(|v| v.as_str()) == Some("assignable")
        })
        .expect("expected decision_taken row for assignable in daemon_logs");
    assert_eq!(assignment.level(), LogLevel::Debug);
    assert_eq!(assignment.team(), Some(&team));
    assert!(assignment.fields().get("input").is_some(), "{assignment:?}");
    let result_text = assignment.fields()["result"].to_string();
    assert!(result_text.contains("1.1"), "{result_text}");
    assert!(result_text.contains("claude-1"), "{result_text}");

    // Outside calls (`git` and `github`) are also recorded at `debug`.
    assert!(
        logs.iter().any(|row| {
            row.event() == LogEvent::OutsideCallCompleted
                && row.fields().get("tool").and_then(|v| v.as_str()) == Some("git")
        }),
        "expected git outside_call_completed row"
    );
    assert!(
        logs.iter().any(|row| {
            row.event() == LogEvent::OutsideCallCompleted
                && row.fields().get("tool").and_then(|v| v.as_str()) == Some("github")
        }),
        "expected github outside_call_completed row"
    );
}

#[tokio::test]
async fn team_start_records_the_initial_round_and_item_lifecycle() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work"),
            investigator("inv-r1", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-r2", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        5,
        false,
    )
    .await;
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let state = rig.state();
    let initial_round = state.teams()[0].rounds()[0].id().clone();
    let author_task = tasks[0].clone();
    rig.stop().await.unwrap();

    let logs = Reader::open(&rig.home.history_file()).unwrap().daemon_logs().unwrap();
    let opening = logs.iter().find(|row| {
        row.event() == LogEvent::RoundChanged
            && row.team() == Some(&team)
            && row.rounds().contains(&initial_round)
            && row.fields().get("change").and_then(|value| value.as_str()) == Some("opened")
    });
    let in_progress = logs.iter().find(|row| {
        row.event() == LogEvent::ItemPhaseChanged
            && row.team() == Some(&team)
            && row.rounds().contains(&initial_round)
            && row.task() == Some(&author_task)
            && row.fields().get("item").and_then(|value| value.as_str()) == Some("1.1")
            && row.fields().get("phase").and_then(|value| value.as_str()) == Some("in_progress")
    });
    assert!(opening.is_some(), "initial round opening is missing: {logs:?}");
    assert!(in_progress.is_some(), "initial item phase is missing: {logs:?}");
}

#[tokio::test]
async fn initial_external_calls_carry_the_team_and_workspace_task() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work"),
            normal("claude-2", "work"),
            investigator("inv-r1", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-r2", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        5,
        true,
    )
    .await;
    let mut config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    config.push_str("\n[log]\nlevel = \"debug\"\n");
    std::fs::write(rig.home.config_file(), config).unwrap();

    rig.start().await;
    let (team, tasks) = rig
        .run(&["claude-1", "claude-2"], ONE, MergeMode::Autopilot, None)
        .await;
    rig.stop().await.unwrap();

    let logs = Reader::open(&rig.home.history_file()).unwrap().daemon_logs().unwrap();
    let calls: Vec<_> = logs
        .iter()
        .filter(|row| row.event() == LogEvent::OutsideCallCompleted)
        .collect();
    for task in tasks {
        assert!(
            calls.iter().any(|row| {
                row.team() == Some(&team)
                    && row.task() == Some(&task)
                    && row.run().is_none()
                    && row.fields().get("tool").and_then(|value| value.as_str()) == Some("git")
                    && row.fields().get("operation").and_then(|value| value.as_str()) == Some("worktree add")
            }),
            "initial worktree add for {task} lacks team/task scope: {calls:?}"
        );
    }
    assert!(
        calls.iter().any(|row| {
            row.team() == Some(&team)
                && row.task().is_none()
                && row.run().is_none()
                && row.fields().get("tool").and_then(|value| value.as_str()) == Some("git")
                && row.fields().get("operation").and_then(|value| value.as_str()) == Some("rev-parse")
        }),
        "initial base-revision lookup lacks team-only scope: {calls:?}"
    );
    assert!(
        calls.iter().any(|row| {
            row.team() == Some(&team)
                && row.task().is_none()
                && row.run().is_none()
                && row.fields().get("tool").and_then(|value| value.as_str()) == Some("agentbus")
                && row.fields().get("operation").and_then(|value| value.as_str()) == Some("team-create")
        }),
        "initial team-create lacks team-only scope: {calls:?}"
    );
}

#[tokio::test]
async fn owner_refusals_are_emitted_inside_a_request_span() {
    let state = solo_state();
    let daemon = Daemon::new(&state, None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let scopes = OwnerScopes::default();
    let dispatch = tracing::Dispatch::new(tracing_subscriber::registry().with(scopes.clone()));
    let (reply, answer) = tokio::sync::oneshot::channel();
    let message = Message::Request {
        authority: agent_core::decide::control::Authority::Legacy,
        client: Client::Cli,
        command: Command::Status(StatusRequest {
            target: Some(Target::Task("task-20261115-090000-none".parse().unwrap())),
        }),
        reply,
    };

    owner.handle(message).with_subscriber(dispatch).await.unwrap();
    answer.await.unwrap().unwrap_err();

    let events = scopes.0.lock().unwrap();
    assert!(
        events.iter().any(|spans| spans.contains(&"request".to_owned())),
        "owner refusal has no request span: {events:?}"
    );
}

#[tokio::test]
async fn one_hundred_idle_team_looks_write_zero_rows_at_info() {
    let state = solo_state();
    let daemon = Daemon::new(&state, None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let db = HistoryDb::open(&path, MaxTextBytes::default()).unwrap();
    let started = History::start(
        db,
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
    let worktree = daemon.home.worktree_dir(&crate::fixtures::repo(), &task(1));
    crate::recorded_worktree::create(&daemon.home, &worktree, "fixture\n");
    for args in [
        &["config", "user.name", "Test"][..],
        &["config", "user.email", "test@example.com"][..],
        &["-c", "commit.gpgsign=false", "commit", "--allow-empty", "-qm", "init"][..],
    ] {
        assert!(
            std::process::Command::new("git")
                .args(args)
                .current_dir(&worktree)
                .status()
                .unwrap()
                .success()
        );
    }
    daemon.attach_origin(&worktree);
    // Assign the item before the measured looks, so that every measured look is idle.
    owner.look_at(&team_id(0));
    owner.team_life().await.unwrap();

    async {
        tracing::info!(
            event = LogEvent::TeamChanged.as_str(),
            team = %team_id(0),
            change = "started",
            "a team is started"
        );
        for _ in 0..100 {
            daemon.clock.advance(time::Duration::seconds(1));
            owner.look_at(&team_id(0));
            owner.team_life().await.unwrap();
        }
    }
    .with_subscriber(dispatch)
    .await;

    started.writer.close().unwrap();
    let rows = Reader::open(&path).unwrap().daemon_logs().unwrap();
    assert_eq!(
        rows.len(),
        1,
        "expected only the initial team_changed row and zero rows across 100 idle looks at info, got {rows:?}"
    );
    assert_eq!(rows[0].event(), LogEvent::TeamChanged);
}

#[tokio::test]
async fn five_repeated_branch_assignment_warnings_are_one_git_failure_with_count_five() {
    let daemon = Daemon::new(&solo_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let db = HistoryDb::open(&path, MaxTextBytes::default()).unwrap();
    let started = History::start(
        db,
        Setup {
            reporter: Arc::new(SilentReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    let layer = HistoryLayer::new(
        LogLevel::Warn,
        SharedClock::new(daemon.clock.clone()),
        Secrets::default(),
        Some(started.history.clone()),
    );
    let dispatch: tracing::Dispatch = tracing_subscriber::registry().with(layer).into();

    async {
        for _ in 0..5 {
            daemon.clock.advance(time::Duration::seconds(1));
            owner.look_at(&team_id(0));
            owner.team_life().await.unwrap();
        }
    }
    .with_subscriber(dispatch)
    .await;

    started.writer.close().unwrap();
    let logs = Reader::open(&path).unwrap().daemon_logs().unwrap();
    let failures: Vec<_> = logs
        .iter()
        .filter(|entry| entry.event() == LogEvent::GitCallFailed)
        .collect();
    assert_eq!(failures.len(), 1, "expected one coalesced branch failure: {logs:?}");
    let failure = failures[0];
    assert_eq!(failure.level(), LogLevel::Warn);
    assert_eq!(failure.count().get(), 5);
    assert_eq!(failure.team(), Some(&team_id(0)));
    assert_eq!(failure.task(), Some(&task(1)));
    assert!(failure.rounds().is_empty(), "{failure:?}");
    assert_eq!(
        failure.fields().get("item").and_then(serde_json::Value::as_str),
        Some("1.1")
    );
}

#[tokio::test]
async fn five_repeated_bus_warnings_coalesce_into_one_row_with_count_five() {
    let state = pair_state();
    let daemon = Daemon::new(&state, Some(Path::new("false")));
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let db = HistoryDb::open(&path, MaxTextBytes::default()).unwrap();
    let started = History::start(
        db,
        Setup {
            reporter: Arc::new(SilentReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    let layer = HistoryLayer::new(
        LogLevel::Warn,
        SharedClock::new(daemon.clock.clone()),
        Secrets::default(),
        Some(started.history.clone()),
    );
    let dispatch: tracing::Dispatch = tracing_subscriber::registry().with(layer).into();
    let round: RoundId = "round-20261115-090000-bus5".parse().unwrap();
    let run: RunId = "run-20261115-090000-bus5".parse().unwrap();
    let team = team_id(0);
    let task_id = task(1);

    async {
        let span = tracing::error_span!(
            "run",
            team = %team,
            rounds = %round,
            task = %task_id,
            run = %run,
        );
        async {
            daemon.clock.advance(time::Duration::seconds(10));
            for step in 0..5 {
                if step > 0 {
                    daemon.clock.advance(time::Duration::seconds(1));
                }
                owner.look_at(&team);
                owner.team_life().await.unwrap();
            }
        }
        .instrument(span)
        .await;
    }
    .with_subscriber(dispatch)
    .await;

    started.writer.close().unwrap();
    let rows = Reader::open(&path).unwrap().daemon_logs().unwrap();
    let bus_rows: Vec<_> = rows.iter().filter(|row| row.event() == LogEvent::BusDown).collect();
    assert_eq!(bus_rows.len(), 1, "expected 1 coalesced bus_down row, got {bus_rows:?}");
    assert_eq!(bus_rows[0].count().get(), 5);
    assert_eq!(bus_rows[0].first_at(), at(10));
    assert_eq!(bus_rows[0].at(), at(14));
    assert_eq!(bus_rows[0].team(), Some(&team));
    assert_eq!(bus_rows[0].rounds(), [round]);
    assert_eq!(bus_rows[0].task(), Some(&task_id));
    assert_eq!(bus_rows[0].run(), Some(&run));
}

#[tokio::test]
async fn a_state_save_replace_failure_records_state_save_failed() {
    let state = solo_state();
    let daemon = Daemon::new(&state, None);
    let (owner, _sinks) = daemon.bare_owner().await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let db = HistoryDb::open(&path, MaxTextBytes::default()).unwrap();
    let started = History::start(
        db,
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
    let dispatch = tracing::Dispatch::new(tracing_subscriber::registry().with(layer));
    let state_path = daemon.home.state_file();
    std::fs::remove_file(&state_path).unwrap();
    std::fs::create_dir(&state_path).unwrap();

    let result = owner.save().with_subscriber(dispatch).await;
    assert!(
        matches!(&result, Err(OwnerError::Store(StoreError::Replace { path, .. })) if path == &state_path),
        "{result:?}"
    );
    started.writer.close().unwrap();

    let logs = Reader::open(&path).unwrap().daemon_logs().unwrap();
    let rows: Vec<_> = logs
        .iter()
        .filter(|row| row.event() == LogEvent::StateSaveFailed)
        .collect();
    assert_eq!(
        rows.len(),
        1,
        "the real replace failure must produce one error: {logs:?}"
    );
    assert_eq!(rows[0].level(), LogLevel::Error);
    assert!(rows[0].team().is_none() && rows[0].task().is_none() && rows[0].run().is_none());
    assert!(
        rows[0]
            .fields()
            .get("error")
            .is_some_and(|error| !error.to_string().is_empty())
    );
}

#[tokio::test]
async fn a_live_daemon_log_write_failure_falls_back_to_stderr_and_the_round_merges() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work"),
            investigator("inv-r1", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-r2", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        5,
        false,
    )
    .await;
    let stderr = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&stderr);
    let layer = HistoryLayer::deferred(
        LogLevel::Info,
        SharedClock::new(agent_runtime::clock::SystemClock),
        Secrets::default(),
    );
    layer.with_stderr_sink(Arc::new(move |line: &str| {
        captured.lock().unwrap().push(line.to_owned());
    }));
    rig.start_with_log_layer(layer).await;
    let db = rusqlite::Connection::open(rig.home.history_file()).unwrap();
    db.execute_batch(
        "CREATE TRIGGER reject_live_daemon_logs BEFORE INSERT ON daemon_logs \
         BEGIN SELECT RAISE(FAIL, 'injected live daemon_logs failure'); END;",
    )
    .unwrap();

    rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let state = rig
        .item_where("1.1", "merged", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    assert!(matches!(
        state.teams()[0].item("1.1".parse().unwrap()).unwrap().phase(),
        ItemPhase::Done {
            completion: Completion::Merged { .. }
        }
    ));
    rig.wait_for("the live daemon-log fallback", || {
        let lines = stderr.lock().unwrap().join("\n");
        lines.contains("the history cannot keep a log entry") && lines.contains("event=run_ended")
    })
    .await;
    let reply = crate::client::Connection::connect(&rig.home.socket_file())
        .await
        .unwrap()
        .request(Client::Cli, Command::Status(StatusRequest { target: None }))
        .await
        .unwrap();
    assert!(matches!(reply, Reply::Teams { .. }), "{reply:?}");
    rig.stop().await.unwrap();
    drop(db);

    let joined = stderr.lock().unwrap().join("\n");
    assert_eq!(
        joined.matches("the history cannot keep a log entry").count(),
        1,
        "{joined}"
    );
    assert!(joined.contains("event=run_ended"), "{joined}");
}

/// Database path passed only to the process-isolated spawned-panic child test.
const SPAWNED_PANIC_DB: &str = "AGENT_TEST_SPAWNED_PANIC_DB";

#[test]
fn a_panic_in_a_spawned_daemon_side_task_records_daemon_panicked() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "daemon::owner::rounds::daemon_log_tests::spawned_daemon_panic_child_process",
            "--nocapture",
        ])
        .env(SPAWNED_PANIC_DB, &path)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "spawned-panic child failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let logs = Reader::open(&path).unwrap().daemon_logs().unwrap();
    let rows: Vec<_> = logs
        .iter()
        .filter(|row| row.event() == LogEvent::DaemonPanicked)
        .collect();
    assert_eq!(rows.len(), 1, "the real spawned panic must produce one row: {logs:?}");
    assert_eq!(rows[0].level(), LogLevel::Error);
    assert!(
        rows[0].fields()["message"]
            .to_string()
            .contains("injected spawned daemon panic")
    );
    assert!(rows[0].fields().get("location").is_some());
    assert!(rows[0].fields().get("thread").is_some());
}

/// Runs in its own test process because installing the panic hook changes process-global state.
#[tokio::test]
async fn spawned_daemon_panic_child_process() {
    let Some(path) = std::env::var_os(SPAWNED_PANIC_DB) else {
        return;
    };
    let db = HistoryDb::open(Path::new(&path), MaxTextBytes::default()).unwrap();
    let started = History::start(
        db,
        Setup {
            reporter: Arc::new(SilentReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    let layer = HistoryLayer::new(
        LogLevel::Info,
        SharedClock::new(agent_runtime::clock::SystemClock),
        Secrets::default(),
        Some(started.history.clone()),
    );
    install_panic_hook(layer.clone());
    let dispatch = tracing::Dispatch::new(tracing_subscriber::registry().with(layer));
    let mut sides = tokio::task::JoinSet::new();
    sides.spawn(async { panic!("injected spawned daemon panic") }.with_subscriber(dispatch.clone()));

    let failure = crate::daemon::join_sides(&mut sides, &dispatch).await;
    assert!(
        matches!(failure, Some(crate::daemon::DaemonError::Join(_))),
        "{failure:?}"
    );
    started.writer.close().unwrap();
}

#[test]
fn an_assignable_decision_with_no_result_writes_no_decision_row() {
    let state = pair_state();
    let daemon = Daemon::new(&state, None);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let db = HistoryDb::open(&path, MaxTextBytes::default()).unwrap();
    let started = History::start(
        db,
        Setup {
            reporter: Arc::new(SilentReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    let layer = HistoryLayer::new(
        LogLevel::Debug,
        SharedClock::new(daemon.clock.clone()),
        Secrets::default(),
        Some(started.history.clone()),
    );
    let subscriber = tracing_subscriber::registry().with(layer);

    let decided = tracing::subscriber::with_default(subscriber, || {
        crate::daemon::team::assignable(&state.teams()[0]).unwrap()
    });
    assert!(decided.is_empty(), "{decided:?}");
    started.writer.close().unwrap();

    let logs = Reader::open(&path).unwrap().daemon_logs().unwrap();
    assert!(
        !logs.iter().any(|row| {
            row.event() == LogEvent::DecisionTaken
                && row.fields().get("decision").and_then(|value| value.as_str()) == Some("assignable")
        }),
        "an empty assignment is not a decision: {logs:?}"
    );
}

#[tokio::test]
async fn unwritable_history_db_writes_events_to_stderr_without_looping_and_finishes_task() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work"),
            investigator("inv-r1", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-r2", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        5,
        false,
    )
    .await;
    rig.start().await;

    let db = rusqlite::Connection::open(rig.home.history_file()).unwrap();
    db.execute_batch(
        "CREATE TRIGGER reject_daemon_logs BEFORE INSERT ON daemon_logs \
         BEGIN SELECT RAISE(FAIL, 'injected daemon_logs failure'); END;",
    )
    .unwrap();

    rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let state = rig
        .item_where("1.1", "merged", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    assert!(matches!(
        state.teams()[0].item("1.1".parse().unwrap()).unwrap().phase(),
        ItemPhase::Done {
            completion: Completion::Merged { .. }
        }
    ));

    let reply = crate::client::Connection::connect(&rig.home.socket_file())
        .await
        .unwrap()
        .request(Client::Cli, Command::Status(StatusRequest { target: None }))
        .await
        .unwrap();
    // Failed daemon-log writes do not increment the domain record loss counter (`HistoryHealth::lost`), so `status`
    // returns `Reply::Teams` rather than `Reply::Overview`.
    assert!(matches!(reply, Reply::Teams { .. }), "{reply:?}");
    rig.stop().await.unwrap();

    // Verify stderr fallback directly when history is unavailable: rate-limited notice + event lines, no recursion.
    let stderr_lines: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&stderr_lines);
    let broken_err = std::io::Error::new(std::io::ErrorKind::PermissionDenied, "history.db is read-only");
    let unavailable = History::unavailable(&broken_err, Arc::new(SilentReporter));
    let daemon = Daemon::new(&solo_state(), None);
    let layer = HistoryLayer::new(
        LogLevel::Info,
        SharedClock::new(daemon.clock.clone()),
        Secrets::default(),
        Some(unavailable),
    );
    layer.with_stderr_sink(Arc::new(move |line: &str| {
        captured.lock().unwrap().push(line.to_owned());
    }));
    let subscriber = tracing_subscriber::registry().with(layer);
    tracing::subscriber::with_default(subscriber, || {
        for _ in 0..3 {
            tracing::info!(
                event = LogEvent::TeamChanged.as_str(),
                change = "started",
                "a team is started"
            );
        }
    });
    let joined = stderr_lines.lock().unwrap().join("\n");
    assert_eq!(
        joined.matches("the history cannot keep a log entry").count(),
        1,
        "{joined}"
    );
    assert_eq!(joined.matches("team_changed").count(), 3, "{joined}");
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one block per level of the event vocabulary: each block is a cause of the events of its level"
)]
fn every_log_event_variant_is_produced_with_its_level_and_ids() {
    let state = solo_state();
    let daemon = Daemon::new(&state, None);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let db = HistoryDb::open(&path, MaxTextBytes::default()).unwrap();
    let started = History::start(
        db,
        Setup {
            reporter: Arc::new(SilentReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    let layer = HistoryLayer::new(
        LogLevel::Debug,
        SharedClock::new(daemon.clock.clone()),
        Secrets::default(),
        Some(started.history.clone()),
    );
    install_panic_hook(layer.clone());
    let subscriber = tracing_subscriber::registry().with(layer);

    let team: TeamId = "team-20261115-090000-all1".parse().unwrap();
    let round: RoundId = "round-20261115-090000-all1".parse().unwrap();
    let task_id: TaskId = "task-20261115-090000-all1".parse().unwrap();
    let run: RunId = "run-20261115-090000-all1".parse().unwrap();

    tracing::subscriber::with_default(subscriber, || {
        let span = tracing::error_span!(
            "run",
            team = %team,
            rounds = %round,
            task = %task_id,
            run = %run,
        );
        let _enter = span.enter();

        // error (3)
        daemon.clock.advance(time::Duration::seconds(1));
        tracing::error!(
            event = LogEvent::StateSaveFailed.as_str(),
            error = "io",
            "cannot save state"
        );
        daemon.clock.advance(time::Duration::seconds(1));
        tracing::error!(
            event = LogEvent::ConfigurationNameMissing.as_str(),
            name = "claude-9",
            "missing name"
        );
        daemon.clock.advance(time::Duration::seconds(1));
        assert!(std::panic::catch_unwind(|| panic!("synthetic panic for daemon_panicked")).is_err());

        // Emitted where a request is refused before the dispatch (crates/agent/src/daemon/access.rs).
        tracing::warn!(
            event = LogEvent::ControlRefused.as_str(),
            command = "stop",
            "a request was refused by the control authorization"
        );
        // warn (16)
        for variant in [
            LogEvent::RoundNothingWoken,
            LogEvent::WorkerStepsUnread,
            LogEvent::AcceptanceCopyUnread,
            LogEvent::ShareReturned,
            LogEvent::MergeBaseGateFailed,
            LogEvent::RunNoToolFailed,
            LogEvent::CliOutputUnreadable,
            LogEvent::RunEndedWithoutStatus,
            LogEvent::RunHung,
            LogEvent::RunQuotaExhausted,
            LogEvent::RunRateLimited,
            LogEvent::BusDown,
            LogEvent::GitCallFailed,
            "git_boundary_refused"
                .parse::<LogEvent>()
                .expect("required boundary event"),
            LogEvent::GithubCallFailed,
            LogEvent::GateCannotStart,
            LogEvent::GatePlanUnreadable,
            LogEvent::GateTimedOut,
            LogEvent::GateLockWaitExpired,
            LogEvent::GateDirtyTree,
            LogEvent::GateLogCopyFailed,
            LogEvent::TestCensusMismatch,
            LogEvent::QuestionsFileInvalid,
            LogEvent::RestartCorrected,
            LogEvent::WorkerRequestDamaged,
            LogEvent::RequestRefused,
            LogEvent::WorktreeSwitchRefused,
            LogEvent::PublishOffBranch,
            LogEvent::PublishForeignCommits,
            LogEvent::InvestigationUndelivered,
            LogEvent::InvestigationKindUnknown,
            LogEvent::FindingsUnavailable,
            LogEvent::CommitGuardOff,
            LogEvent::CommitGuardBypassed,
            LogEvent::CommitRefusedForeignMerge,
            LogEvent::CommitRefusedWorkerStep,
            LogEvent::ExcludedNotOnBus,
            LogEvent::QuestionsSelfAnswered,
            LogEvent::RulesEntryIgnored,
            LogEvent::StageCheckFinished,
            LogEvent::ResourceDeviceMissing,
            LogEvent::ResourceWaitRefused,
        ] {
            daemon.clock.advance(time::Duration::seconds(1));
            tracing::warn!(
                event = variant.as_str(),
                variant_name = variant.as_str(),
                "warning event"
            );
        }

        // info (8)
        for variant in [
            LogEvent::PlanSeeded,
            LogEvent::PublishSkipped,
            LogEvent::MergeQueueNext,
            LogEvent::MergeBaseUpdated,
            LogEvent::ReleaseCommitMade,
            LogEvent::ReleaseConflictResolved,
            LogEvent::WorkerRequestReturned,
            LogEvent::WorkerRequestRequeued,
            LogEvent::RunNoToolRetry,
            LogEvent::ShiftNoFreeAgent,
            LogEvent::TeamChanged,
            LogEvent::MembersTraded,
            LogEvent::ShareGiven,
            LogEvent::ShareReminded,
            LogEvent::ShareDropped,
            LogEvent::RunOutsideRound,
            LogEvent::SplitRefusedSolo,
            LogEvent::PlanUnreadableTold,
            LogEvent::ItemlessWorkUnpublished,
            LogEvent::CoordinatorWorkUnpublished,
            LogEvent::RoundChanged,
            LogEvent::ItemPhaseChanged,
            LogEvent::TaskStatusChanged,
            LogEvent::RunStarted,
            LogEvent::RunEnded,
            LogEvent::TaskWaitsForAgent,
            LogEvent::SerenaReminded,
            LogEvent::CommitReminded,
            LogEvent::CommitFollowed,
            LogEvent::ContextReminded,
            LogEvent::CommitCut,
            LogEvent::WorkerWaitReturned,
            LogEvent::WorkerStepGiven,
            LogEvent::WorkerStepWaiting,
            LogEvent::WorkerStepHandedBack,
            LogEvent::WorkerResultRated,
            LogEvent::WorkerRequestEnded,
            LogEvent::WorkerDeprioritised,
            LogEvent::WorkerRestored,
            LogEvent::GateTriageAsked,
            LogEvent::GateTriageNotAsked,
            LogEvent::ReviewChecklistAsked,
            LogEvent::ReviewChecklistEnded,
            LogEvent::TaskAgentChanged,
            LogEvent::TaskWaitForFreeAgent,
            LogEvent::WorktreeSwitched,
            LogEvent::InvestigationStarted,
            LogEvent::InvestigationAnswered,
            LogEvent::MergeConflictInvestigated,
            LogEvent::InvestigationRequeued,
            LogEvent::InvestigationFailed,
            LogEvent::FindingsShown,
            LogEvent::RecordsMoved,
            LogEvent::GateStarted,
            LogEvent::GateFinished,
            LogEvent::GateDropped,
            LogEvent::MemberFinishedRepeat,
            LogEvent::VerifyCheckoutRemoved,
            LogEvent::ResourceAcquired,
            LogEvent::ResourceReleased,
            LogEvent::SupervisorRequested,
            LogEvent::RoomPosted,
            LogEvent::DiskReclaimed,
            LogEvent::ProposalOpened,
            LogEvent::ProposalVoted,
            LogEvent::ProposalResolved,
        ] {
            daemon.clock.advance(time::Duration::seconds(1));
            tracing::info!(event = variant.as_str(), variant_name = variant.as_str(), "info event");
        }

        // debug (2)
        daemon.clock.advance(time::Duration::seconds(1));
        log_decision("assignable", &json!({"team": team.as_str()}), &json!([]));
        daemon.clock.advance(time::Duration::seconds(1));
        log_outside_call("git", "status", Duration::from_millis(5), Some(0), "ok");
        emit_the_names_of_the_daemon_causes(&daemon);
    });

    started.writer.close().unwrap();
    let rows = Reader::open(&path).unwrap().daemon_logs().unwrap();
    let seen: BTreeSet<LogEvent> = rows.iter().map(agent_core::log::LogEntry::event).collect();
    let expected: BTreeSet<LogEvent> = LogEvent::ALL.iter().copied().collect();
    assert_eq!(seen, expected, "every LogEvent variant must be recorded in daemon_logs");

    for row in &rows {
        assert_eq!(row.level(), row.event().level());
        assert_eq!(row.team(), Some(&team));
        assert_eq!(row.rounds(), std::slice::from_ref(&round));
        assert_eq!(row.task(), Some(&task_id));
        assert_eq!(row.run(), Some(&run));
    }
}

/// Emits, a second apart and each at its level, the names that `daemon_log_cause_tests` provokes by their causes.
fn emit_the_names_of_the_daemon_causes(daemon: &Daemon) {
    for variant in [
        LogEvent::SnapshotFailed,
        LogEvent::SnapshotLarge,
        LogEvent::CheckpointFailed,
    ] {
        daemon.clock.advance(time::Duration::seconds(1));
        tracing::warn!(
            event = variant.as_str(),
            variant_name = variant.as_str(),
            "snapshot warning"
        );
    }
    for variant in [
        LogEvent::DeliveryClosed,
        LogEvent::DaemonTaskFailed,
        LogEvent::TeamNotStarted,
        LogEvent::NotificationFailed,
        LogEvent::HistoryRecordIncomplete,
        LogEvent::DaemonStarted,
        LogEvent::DaemonOutageRecorded,
        LogEvent::DaemonStopRequested,
        LogEvent::DaemonStopped,
        LogEvent::RequestDelegated,
        LogEvent::QuestionsAnswered,
        LogEvent::ControlUsed,
        LogEvent::ChecksDecided,
        LogEvent::PlanCheckLockBusy,
        LogEvent::PlanCheckNotJudged,
        LogEvent::ReviewsRequested,
        LogEvent::SecurityCheckStarted,
        LogEvent::SecurityCheckSkipped,
        LogEvent::SecurityCheckEnded,
        LogEvent::ReviewReportLate,
        LogEvent::NotificationSent,
        LogEvent::QuestionsFileOpened,
        LogEvent::PeerGone,
        LogEvent::BuildDirectoryRemoved,
        LogEvent::GithubStepWaiting,
        LogEvent::GithubStepResumed,
        LogEvent::TaskHandedOver,
        LogEvent::TeamRemoved,
        LogEvent::SerenaReminderRefused,
        LogEvent::SandboxApplied,
        LogEvent::StrictReaderSkipped,
        LogEvent::ReaderProgramMissing,
        LogEvent::SandboxUnavailable,
        LogEvent::BusHostFailed,
        LogEvent::PackedRefsNotRelocated,
        LogEvent::CliSettingsChanged,
        LogEvent::BaseRefMoved,
        LogEvent::OwnerBusy,
        LogEvent::RunLimitsApplied,
        LogEvent::RunLimitsNotApplied,
        LogEvent::RunCgroupFailed,
    ] {
        daemon.clock.advance(time::Duration::seconds(1));
        match variant.level() {
            LogLevel::Error => tracing::error!(event = variant.as_str(), "error event"),
            LogLevel::Warn => tracing::warn!(event = variant.as_str(), "warning event"),
            LogLevel::Info => tracing::info!(event = variant.as_str(), "info event"),
            LogLevel::Debug => tracing::debug!(event = variant.as_str(), "debug event"),
        }
    }
}

#[tokio::test]
async fn remaining_daemon_diagnostics_are_retained_in_history_and_history_losses_stay_stderr_only() {
    let mut daemon = Daemon::new(&solo_state(), None);
    daemon.scenario(1, "done");
    daemon.start().await;
    daemon.status_is(1, agent_core::status::TaskStatus::Done).await;
    daemon.stop().await.unwrap();

    let db = HistoryDb::open(&daemon.home.history_file(), MaxTextBytes::default()).unwrap();
    let started = History::start(
        db,
        Setup {
            reporter: Arc::new(SilentReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    let stderr_lines: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&stderr_lines);
    let layer = HistoryLayer::new(
        LogLevel::Debug,
        SharedClock::new(daemon.clock.clone()),
        Secrets::default(),
        Some(started.history.clone()),
    );
    layer.with_stderr_sink(Arc::new(move |line: &str| {
        captured.lock().unwrap().push(line.to_owned());
    }));
    let dispatch: tracing::Dispatch = tracing_subscriber::registry().with(layer).into();

    async {
        let (_, stream) = std::os::unix::net::UnixStream::pair().unwrap();
        let owned: std::os::fd::OwnedFd = stream.into();
        let std_listener = std::os::unix::net::UnixListener::from(owned);
        std_listener.set_nonblocking(true).unwrap();
        let bad_listener = tokio::net::UnixListener::from_std(std_listener).unwrap();
        let (inbox, _rx) = tokio::sync::mpsc::channel(1);
        let shutdown = tokio_util::sync::CancellationToken::new();
        let cancel = shutdown.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(15)).await;
            cancel.cancel();
        });
        crate::daemon::server::serve(bad_listener, inbox, shutdown).await;

        agent_runtime::history::TracingReporter.report(&Problem {
            cause: agent_runtime::history::Cause::Unavailable,
            detail: "simulated history write loss".to_owned(),
        });
    }
    .with_subscriber(dispatch)
    .await;

    started.writer.close().unwrap();

    let logs = Reader::open(&daemon.home.history_file())
        .unwrap()
        .daemon_logs()
        .unwrap();
    let no_token = logs
        .iter()
        .find(|row| row.event() == LogEvent::GithubCallFailed && row.message().contains("the home has no GitHub token"))
        .expect("expected missing GitHub token diagnostic in daemon_logs");
    assert_eq!(no_token.level(), LogLevel::Warn);
    assert_eq!(no_token.module(), "agent::daemon");

    let accept_failed = logs
        .iter()
        .find(|row| row.event() == LogEvent::RequestRefused && row.message() == "cannot accept a connection")
        .expect("expected socket accept failure diagnostic in daemon_logs");
    assert_eq!(accept_failed.level(), LogLevel::Warn);
    assert_eq!(accept_failed.module(), "agent::daemon::server");
    assert!(
        accept_failed
            .fields()
            .get("error")
            .is_some_and(|val| !val.to_string().is_empty()),
        "{accept_failed:?}"
    );

    let joined_stderr = stderr_lines.lock().unwrap().join("\n");
    assert!(
        joined_stderr.contains("the history cannot keep some records"),
        "expected history loss warning on stderr, got: {joined_stderr}"
    );
    assert!(
        !logs
            .iter()
            .any(|row| row.message().contains("the history cannot keep some records")),
        "history loss warning must stay stderr-only to avoid recursion: {logs:?}"
    );
}

/// Exercises an autopilot round with a malformed CLI line and an initial merge refusal before human merge,
/// recording `CliOutputUnreadable`, `TeamChanged`, `RoundChanged`, `ItemPhaseChanged`, `TaskStatusChanged`,
/// `RunStarted`, `RunEnded`, `DecisionTaken`, `OutsideCallCompleted`, and `GithubCallFailed`.
async fn record_autopilot_round_events(observed: &mut BTreeSet<LogEvent>) {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "script:badline"),
            investigator("inv-r1", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-r2", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        5,
        false,
    )
    .await;
    rig.github.answer_merges(super::fake_github::MergeAnswer::Refuse(403));
    let mut cfg = std::fs::read_to_string(rig.home.config_file()).unwrap();
    cfg.push_str("\n[log]\nlevel = \"debug\"\n");
    std::fs::write(rig.home.config_file(), cfg).unwrap();
    let scripts = rig.home.root().join("fake-scripts");
    std::fs::create_dir_all(&scripts).unwrap();
    std::fs::write(
        scripts.join("badline.sh"),
        "set -eu\nprintf 'not-valid-json-line\\n'\nprintf 'ok\\n' > work.txt\ngit add work.txt\n\
         git -c user.name=Fake -c user.email=fake@example.com -c commit.gpgsign=false commit -qm 'Item 1.1'\n",
    )
    .unwrap();
    rig.start().await;
    rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.notification_with("could not be merged").await;
    rig.github.merged_by_a_human(1);
    let round_state = rig
        .item_where("1.1", "merged", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    rig.stop().await.unwrap();

    let rig_team = round_state.teams()[0].id().clone();
    let rig_round = round_state.teams()[0].rounds()[0].id().clone();
    let author_member = &round_state.teams()[0].crew().roster()[0].1;
    let author_task = author_member.task().clone();
    let author_run = author_member.runs()[0].id().clone();

    let rig_logs = Reader::open(&rig.home.history_file()).unwrap().daemon_logs().unwrap();
    for required in [
        LogEvent::CliOutputUnreadable,
        LogEvent::GithubCallFailed,
        LogEvent::TeamChanged,
        LogEvent::RoundChanged,
        LogEvent::ItemPhaseChanged,
        LogEvent::TaskStatusChanged,
        LogEvent::RunStarted,
        LogEvent::RunEnded,
        LogEvent::DecisionTaken,
        LogEvent::OutsideCallCompleted,
    ] {
        let row = rig_logs
            .iter()
            .find(|entry| entry.event() == required && entry.team() == Some(&rig_team))
            .unwrap_or_else(|| panic!("missing {required} with team in autopilot round logs: {rig_logs:?}"));
        assert_eq!(row.level(), required.level());
        if matches!(
            required,
            LogEvent::CliOutputUnreadable | LogEvent::RunStarted | LogEvent::RunEnded
        ) {
            assert_eq!(row.rounds(), std::slice::from_ref(&rig_round));
            assert_eq!(row.task(), Some(&author_task));
            assert_eq!(row.run(), Some(&author_run));
        }
        observed.insert(required);
    }
}

/// Resumes or unpauses `task(1)` on `owner`.
async fn send_task_control(owner: &mut crate::daemon::owner::Owner, unpause: bool) {
    let control = agent_core::protocol::ControlRequest {
        target: Target::Task(task(1)),
    };
    let command = if unpause {
        Command::Unpause(control)
    } else {
        Command::Resume(control)
    };
    let (reply, _rx) = tokio::sync::oneshot::channel();
    owner
        .handle(Message::Request {
            authority: agent_core::decide::control::Authority::Legacy,
            client: Client::Cli,
            command,
            reply,
        })
        .await
        .unwrap();
}

/// Exercises owner and runtime failure causes (`RestartCorrected`, `RunEndedWithoutStatus`, `RunQuotaExhausted`,
/// `RunRateLimited`, `RunHung`, `QuestionsFileInvalid` in both `owner.rs` and `owner/answers.rs`, `BusDown`,
/// `RequestRefused`, `ConfigurationNameMissing` for `agent` and `repo`, `StateSaveFailed`, and `GitCallFailed`).
async fn record_owner_and_runtime_failure_events(dir: &Path, base_daemon: &Daemon) {
    let (mut owner, _sinks) = base_daemon.bare_owner().await;
    base_daemon.scenario(1, "nostatus");
    owner.start_queued().await.unwrap();
    let running_state = owner.parts.state.clone();
    let joined = owner.runs.join_next_with_id().await.unwrap();
    owner.settle_joined(joined).await.unwrap();

    let recover_daemon = Daemon::new(&running_state, None);
    let (mut recovering_owner, _recover_sinks) = recover_daemon.bare_owner().await;
    recovering_owner.recover().await.unwrap();

    for (index, scenario) in ["quota", "ratelimit", "hang"].into_iter().enumerate() {
        base_daemon.scenario(1, scenario);
        send_task_control(&mut owner, index > 0).await;
        owner.start_queued().await.unwrap();
        let joined = owner.runs.join_next_with_id().await.unwrap();
        owner.settle_joined(joined).await.unwrap();
    }

    let missing_q = dir.join("missing-questions.md");
    base_daemon.scenario(1, &format!("questions {}", missing_q.display()));
    owner.start_queued().await.unwrap();
    let joined = owner.runs.join_next_with_id().await.unwrap();
    owner.settle_joined(joined).await.unwrap();

    let qfile = base_daemon.run_questions_file(1, 1);
    base_daemon.scenario(1, &format!("questions {}", qfile.display()));
    send_task_control(&mut owner, false).await;
    owner.start_queued().await.unwrap();
    let joined = owner.runs.join_next_with_id().await.unwrap();
    owner.settle_joined(joined).await.unwrap();
    // The human saves the copy the human answers, in the records, with the marker and no verdict: an incomplete save.
    let copy = base_daemon.home.questions_file(&task(1), std::num::NonZeroU32::MIN);
    let mut text = std::fs::read_to_string(&copy).unwrap();
    text.push_str("\n**ANSWERED**\n");
    std::fs::write(&copy, text).unwrap();
    owner
        .reported(crate::daemon::questions::watch::Report::Rescan)
        .await
        .unwrap();

    let pair_daemon = Daemon::new(&pair_state(), Some(Path::new("false")));
    let (mut pair_owner, _pair_sinks) = pair_daemon.bare_owner().await;
    pair_owner.look_at(&team_id(0));
    pair_owner.team_life().await.unwrap();

    let (reply, answer) = tokio::sync::oneshot::channel();
    pair_owner
        .handle(Message::Request {
            authority: agent_core::decide::control::Authority::Legacy,
            client: Client::Cli,
            command: Command::Status(StatusRequest {
                target: Some(Target::Task("task-20261115-090000-none".parse().unwrap())),
            }),
            reply,
        })
        .await
        .unwrap();
    answer.await.unwrap().unwrap_err();

    Box::pin(record_config_and_storage_failure_events(dir)).await;
}

/// Exercises `ConfigurationNameMissing` (for both `agent` and `repo`), `StateSaveFailed`, and `GitCallFailed`.
async fn record_config_and_storage_failure_events(dir: &Path) {
    let missing_cfg_daemon = Daemon::new(&pair_state(), None);
    std::fs::write(
        missing_cfg_daemon.home.config_file(),
        "[agents.claude-1]\ncli = \"claude\"\n[plan]\nbounces = 0\n[tiers]\nnormal = [\"claude-1\"]\n\
         [repos.team-agents]\nbase_branch = \"main\"\ngate = [\"true\"]\n",
    )
    .unwrap();
    let (mut missing_agent_owner, _s1) = missing_cfg_daemon.bare_owner().await;
    missing_agent_owner.start_queued().await.unwrap();

    let missing_repo_daemon = Daemon::new(&solo_state(), None);
    missing_repo_daemon.scenario(1, "done");
    std::fs::write(
        missing_repo_daemon.home.config_file(),
        "[agents.claude-1]\ncli = \"claude\"\n[plan]\nbounces = 0\n[tiers]\nnormal = [\"claude-1\"]\n\
         [repos.other-repo]\nbase_branch = \"main\"\ngate = [\"true\"]\n",
    )
    .unwrap();
    let (mut missing_repo_owner, _s2) = missing_repo_daemon.bare_owner().await;
    missing_repo_owner.start_queued().await.unwrap();

    let save_daemon = Daemon::new(&solo_state(), None);
    let (save_owner, _s3) = save_daemon.bare_owner().await;
    let state_path = save_daemon.home.state_file();
    std::fs::remove_file(&state_path).unwrap();
    std::fs::create_dir(&state_path).unwrap();
    save_owner.save().await.unwrap_err();

    let git_span = tracing::error_span!("task", team = %team_id(0), task = %task(1));
    let git = agent_runtime::git::Git::new(
        dir.to_str().unwrap().parse().unwrap(),
        agent_runtime::git::CommitIdentity::new("Test".to_owned(), "test@example.com".to_owned(), None),
    );
    git.rev_parse(&agent_runtime::git::Revision::Head)
        .instrument(git_span)
        .await
        .unwrap_err();
}

/// Exercises `GateCannotStart`, `GateTimedOut`, and `GateDirtyTree` via `gate::run_recorded`.
async fn record_gate_failure_events(dir: &Path, history: History) {
    let gate_daemon = Daemon::new(&solo_state(), None);
    let gate_store = Arc::new(
        agent_runtime::store::StateStore::open(gate_daemon.home.clone())
            .await
            .unwrap(),
    );
    let (events_tx, _events_rx) = tokio::sync::broadcast::channel(16);
    let (gate_queue, gate_rx) = crate::daemon::gate::GateQueue::new();
    let gate_shutdown = tokio_util::sync::CancellationToken::new();
    let abs = |p: &Path| p.to_str().unwrap().parse::<agent_core::config::AbsolutePath>().unwrap();
    let gate_parts = crate::daemon::gate::GateParts {
        store: Arc::clone(&gate_store),
        clock: SharedClock::new(gate_daemon.clock.clone()),
        events: events_tx,
        agent_binary_dir: abs(Path::new("/opt/bin")),
        agent_path: vec![abs(Path::new("/usr/bin")), abs(Path::new("/bin"))],
        stop_grace: Duration::from_secs(1),
        lock_wait_limit: crate::daemon::gate::LOCK_WAIT_LIMIT,
    };
    let worktree = gate_daemon.home.worktree_dir(&crate::fixtures::repo(), &task(1));
    crate::recorded_worktree::create(&gate_daemon.home, &worktree, "fixture\n");
    for args in [
        &["config", "user.name", "Test"][..],
        &["config", "user.email", "test@example.com"][..],
        &["-c", "commit.gpgsign=false", "commit", "--allow-empty", "-qm", "init"][..],
    ] {
        assert!(
            std::process::Command::new("git")
                .args(args)
                .current_dir(&worktree)
                .status()
                .unwrap()
                .success()
        );
    }

    let cmd = |script: &str| {
        agent_core::config::CommandLine::try_from(vec!["sh".to_owned(), "-c".to_owned(), script.to_owned()]).unwrap()
    };
    let mut replies = Vec::new();
    for (wt, script, timeout) in [
        (abs(&dir.join("nonexistent-worktree")), "true", Duration::from_secs(5)),
        (abs(&worktree), "sleep 30", Duration::from_millis(50)),
        (abs(&worktree), "printf 'dirty\\n' > dirty.txt", Duration::from_secs(5)),
    ] {
        let (reply, answer) = tokio::sync::oneshot::channel();
        gate_queue
            .enqueue(crate::daemon::gate::GateJob {
                task: task(1),
                team: team_id(0),
                role: agent_core::kinds::Role::Solo,
                worktree: wt,
                command: cmd(script),
                checks: Vec::new(),
                timeout,
                answered_at: None,
                cancel: tokio_util::sync::CancellationToken::new(),
                hold: None,
                reply,
            })
            .unwrap();
        replies.push(answer);
    }
    // The gates of this test judge their records, not the sandbox: the daemon directory here has no `agent` wrapper.
    let policy = agent_core::config::Config::from_toml_str(
        "[agents.codex]\ncli = \"codex\"\n[tiers]\nnormal = [\"codex\"]\n[verify]\nsandbox = false\n",
    )
    .unwrap();
    let gate_task = tokio::spawn(
        crate::daemon::gate::run_configured(
            gate_rx,
            gate_parts,
            history,
            crate::daemon::gate::GateConfiguration::from(&policy),
            gate_shutdown.clone(),
        )
        .with_subscriber(tracing::dispatcher::get_default(Clone::clone)),
    );
    replies.remove(0).await.unwrap().unwrap_err();
    replies.remove(0).await.unwrap().unwrap();
    replies.remove(0).await.unwrap().unwrap();
    gate_shutdown.cancel();
    gate_task.await.unwrap();
}

/// Exercises `GateLockWaitExpired` via `gate::run_configured`: a gate command that marks a wait for the machine test
/// lock longer than the wait limit is stopped as a busy lock and records the wait.
async fn record_gate_lock_wait_event(history: History) {
    let gate_daemon = Daemon::new(&solo_state(), None);
    let gate_store = Arc::new(
        agent_runtime::store::StateStore::open(gate_daemon.home.clone())
            .await
            .unwrap(),
    );
    let (events_tx, _events_rx) = tokio::sync::broadcast::channel(16);
    let (gate_queue, gate_rx) = crate::daemon::gate::GateQueue::new();
    let gate_shutdown = tokio_util::sync::CancellationToken::new();
    let abs = |p: &Path| p.to_str().unwrap().parse::<agent_core::config::AbsolutePath>().unwrap();
    let gate_parts = crate::daemon::gate::GateParts {
        store: Arc::clone(&gate_store),
        clock: SharedClock::new(gate_daemon.clock.clone()),
        events: events_tx,
        agent_binary_dir: abs(Path::new("/opt/bin")),
        agent_path: vec![abs(Path::new("/usr/bin")), abs(Path::new("/bin"))],
        stop_grace: Duration::from_secs(1),
        // A wait past this limit ends the gate, so the test needs only a short one.
        lock_wait_limit: Duration::from_secs(1),
    };
    let worktree = gate_daemon.home.worktree_dir(&crate::fixtures::repo(), &task(1));
    crate::recorded_worktree::create(&gate_daemon.home, &worktree, "fixture\n");
    for args in [
        &["config", "user.name", "Test"][..],
        &["config", "user.email", "test@example.com"][..],
        &["-c", "commit.gpgsign=false", "commit", "--allow-empty", "-qm", "init"][..],
    ] {
        assert!(
            std::process::Command::new("git")
                .args(args)
                .current_dir(&worktree)
                .status()
                .unwrap()
                .success()
        );
    }

    // The command marks a wait for the machine test lock in the checkout's temporary directory and keeps working.
    let script = "printf 'waiting %s\\n' \"$(date +%s)\" > \"$TEST_LOCK_MARK\"; sleep 30";
    let (reply, answer) = tokio::sync::oneshot::channel();
    gate_queue
        .enqueue(crate::daemon::gate::GateJob {
            task: task(1),
            team: team_id(0),
            role: agent_core::kinds::Role::Solo,
            worktree: abs(&worktree),
            command: agent_core::config::CommandLine::try_from(vec![
                "sh".to_owned(),
                "-c".to_owned(),
                script.to_owned(),
            ])
            .unwrap(),
            checks: Vec::new(),
            timeout: Duration::from_secs(30),
            answered_at: None,
            cancel: tokio_util::sync::CancellationToken::new(),
            hold: None,
            reply,
        })
        .unwrap();
    // The gate of this test judges its record, not the sandbox: the daemon directory here has no `agent` wrapper.
    let policy = agent_core::config::Config::from_toml_str(
        "[agents.codex]\ncli = \"codex\"\n[tiers]\nnormal = [\"codex\"]\n[verify]\nsandbox = false\n",
    )
    .unwrap();
    let gate_task = tokio::spawn(
        crate::daemon::gate::run_configured(
            gate_rx,
            gate_parts,
            history,
            crate::daemon::gate::GateConfiguration::from(&policy),
            gate_shutdown.clone(),
        )
        .with_subscriber(tracing::dispatcher::get_default(Clone::clone)),
    );
    answer.await.unwrap().unwrap();
    gate_shutdown.cancel();
    gate_task.await.unwrap();
}

/// Records a census mismatch through the configured gate service.
async fn record_census_failure_event(history: History) {
    use std::os::unix::fs::PermissionsExt;

    let gate_daemon = Daemon::new(&solo_state(), None);
    let gate_store = Arc::new(
        agent_runtime::store::StateStore::open(gate_daemon.home.clone())
            .await
            .unwrap(),
    );
    let (events_tx, _events_rx) = tokio::sync::broadcast::channel(16);
    let (gate_queue, gate_rx) = crate::daemon::gate::GateQueue::new();
    let gate_shutdown = tokio_util::sync::CancellationToken::new();
    let abs = |p: &Path| p.to_str().unwrap().parse::<agent_core::config::AbsolutePath>().unwrap();
    let bin = gate_daemon.home.root().join("census-bin");
    std::fs::create_dir_all(&bin).unwrap();
    let cargo = bin.join("cargo");
    std::fs::write(
        &cargo,
        r#"#!/bin/sh
set -eu
echo '{"rust-suites":{"fixture":{"testcases":{"a":{"ignored":false}}}}}'
"#,
    )
    .unwrap();
    std::fs::set_permissions(cargo, std::fs::Permissions::from_mode(0o700)).unwrap();
    let gate_parts = crate::daemon::gate::GateParts {
        store: Arc::clone(&gate_store),
        clock: SharedClock::new(gate_daemon.clock.clone()),
        events: events_tx,
        agent_binary_dir: abs(Path::new("/opt/bin")),
        agent_path: vec![abs(&bin), abs(Path::new("/usr/bin")), abs(Path::new("/bin"))],
        stop_grace: Duration::from_secs(1),
        lock_wait_limit: crate::daemon::gate::LOCK_WAIT_LIMIT,
    };
    let worktree = gate_daemon.home.worktree_dir(&crate::fixtures::repo(), &task(1));
    crate::recorded_worktree::create(&gate_daemon.home, &worktree, "fixture\n");
    for args in [
        &["config", "user.name", "Test"][..],
        &["config", "user.email", "test@example.com"][..],
        &["-c", "commit.gpgsign=false", "commit", "--allow-empty", "-qm", "init"][..],
    ] {
        assert!(
            std::process::Command::new("git")
                .args(args)
                .current_dir(&worktree)
                .status()
                .unwrap()
                .success()
        );
    }

    let cmd = |script: &str| {
        agent_core::config::CommandLine::try_from(vec!["sh".to_owned(), "-c".to_owned(), script.to_owned()]).unwrap()
    };
    let (reply, answer) = tokio::sync::oneshot::channel();
    gate_queue
        .enqueue(crate::daemon::gate::GateJob {
            task: task(1),
            team: team_id(0),
            role: agent_core::kinds::Role::Solo,
            worktree: abs(&worktree),
            command: cmd("echo 'Summary [0.1s] 0 tests run: 0 passed, 0 skipped'"),
            checks: Vec::new(),
            timeout: Duration::from_secs(5),
            answered_at: None,
            cancel: tokio_util::sync::CancellationToken::new(),
            hold: None,
            reply,
        })
        .unwrap();
    // The gates of this test judge their records, not the sandbox: the daemon directory here has no `agent` wrapper.
    let policy = agent_core::config::Config::from_toml_str(
        r#"[agents.codex]
cli = "codex"
[tiers]
normal = ["codex"]
[verify]
sandbox = false
census = "nextest"
"#,
    )
    .unwrap();
    let gate_task = tokio::spawn(
        crate::daemon::gate::run_configured(
            gate_rx,
            gate_parts,
            history,
            crate::daemon::gate::GateConfiguration::from(&policy),
            gate_shutdown.clone(),
        )
        .with_subscriber(tracing::dispatcher::get_default(Clone::clone)),
    );
    answer.await.unwrap().unwrap();
    gate_shutdown.cancel();
    gate_task.await.unwrap();
}

/// Verifies that `logs` contains every owner, runtime, and gate failure event with its level and scope IDs.
fn assert_owner_and_gate_failure_logs(logs: &[agent_core::log::LogEntry], observed: &mut BTreeSet<LogEvent>) {
    for run_event in [
        LogEvent::RunEndedWithoutStatus,
        LogEvent::RunQuotaExhausted,
        LogEvent::RunRateLimited,
        LogEvent::RunHung,
    ] {
        let row = logs
            .iter()
            .find(|entry| entry.event() == run_event && entry.run().is_some())
            .unwrap_or_else(|| panic!("missing {run_event} with run scope in {logs:?}"));
        assert_eq!(row.level(), LogLevel::Warn);
        assert_eq!(row.team(), Some(&team_id(0)));
        assert_eq!(row.task(), Some(&task(1)));
        observed.insert(run_event);
    }
    assert!(
        logs.iter().any(|entry| {
            entry.event() == LogEvent::RunEndedWithoutStatus && entry.message() == "a run cannot be started"
        }),
        "expected fail_to_start diagnostic in daemon_logs: {logs:?}"
    );

    for expected_module in ["agent::daemon::owner", "agent::daemon::owner::answers"] {
        assert!(
            logs.iter().any(|entry| {
                entry.event() == LogEvent::QuestionsFileInvalid
                    && entry.module() == expected_module
                    && entry.team() == Some(&team_id(0))
                    && entry.task() == Some(&task(1))
            }),
            "missing {expected_module} QuestionsFileInvalid row: {logs:?}"
        );
    }
    observed.insert(LogEvent::QuestionsFileInvalid);

    for expected_kind in ["agent", "repo"] {
        let row = logs
            .iter()
            .find(|entry| {
                entry.event() == LogEvent::ConfigurationNameMissing
                    && entry.module() == "agent::daemon::owner"
                    && entry.fields().get("kind").and_then(|v| v.as_str()) == Some(expected_kind)
            })
            .unwrap_or_else(|| panic!("missing ConfigurationNameMissing for kind={expected_kind}: {logs:?}"));
        assert_eq!(row.level(), LogLevel::Error);
        assert_eq!(row.team(), Some(&team_id(0)));
        assert!(row.task().is_some());
    }
    observed.insert(LogEvent::ConfigurationNameMissing);
    let census = logs
        .iter()
        .find(|row| row.event() == LogEvent::TestCensusMismatch)
        .unwrap();
    assert_eq!(census.fields().get("listed"), Some(&serde_json::json!(1)));
    assert_eq!(census.fields().get("ran"), Some(&serde_json::json!(0)));
    assert_eq!(census.fields().get("skipped"), Some(&serde_json::json!(0)));

    for (event, expected_team, expected_task) in [
        (LogEvent::RestartCorrected, None, None),
        (LogEvent::BusDown, Some(team_id(0)), None),
        (LogEvent::RequestRefused, None, None),
        (LogEvent::StateSaveFailed, None, None),
        (LogEvent::GitCallFailed, Some(team_id(0)), Some(task(1))),
        (LogEvent::GateCannotStart, Some(team_id(0)), Some(task(1))),
        (LogEvent::GateTimedOut, Some(team_id(0)), Some(task(1))),
        (LogEvent::GateLockWaitExpired, Some(team_id(0)), Some(task(1))),
        (LogEvent::GateDirtyTree, Some(team_id(0)), Some(task(1))),
        (LogEvent::TestCensusMismatch, Some(team_id(0)), Some(task(1))),
    ] {
        let row = logs
            .iter()
            .find(|entry| entry.event() == event)
            .unwrap_or_else(|| panic!("missing {event} in {logs:?}"));
        assert_eq!(row.level(), event.level());
        assert_eq!(row.team(), expected_team.as_ref(), "wrong team for {event}: {row:?}");
        assert_eq!(row.task(), expected_task.as_ref(), "wrong task for {event}: {row:?}");
        observed.insert(event);
    }
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "exhaustive event scenarios stay together; questions-2 permits additions only to this test"
)]
async fn every_production_log_event_cause_is_recorded_with_its_level_and_scope_ids() {
    let mut observed = BTreeSet::new();
    record_autopilot_round_events(&mut observed).await;
    record_round_nothing_woken(&mut observed).await;
    super::findings_tests::record_findings_events(&mut observed).await;
    super::merged_on_github_tests::record_publish_skipped(&mut observed).await;
    super::per_item_merge_up_to_date::record_per_item_merge_events(&mut observed).await;
    super::per_item_release::record_per_item_release_events(&mut observed).await;
    Box::pin(crate::daemon::owner::gate::triage::tests::record_gate_triage_events(
        &mut observed,
    ))
    .await;
    super::worker_checklist_tests::record_review_checklist_events(&mut observed).await;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let db = HistoryDb::open(&path, MaxTextBytes::default()).unwrap();
    let started = History::start(
        db,
        Setup {
            reporter: Arc::new(SilentReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    let base_daemon = Daemon::new(&solo_state(), Some(Path::new("false")));
    let layer = HistoryLayer::new(
        LogLevel::Debug,
        SharedClock::new(base_daemon.clock.clone()),
        Secrets::default(),
        Some(started.history.clone()),
    );
    let dispatch: tracing::Dispatch = tracing_subscriber::registry().with(layer).into();

    Box::pin(async {
        Box::pin(record_owner_and_runtime_failure_events(dir.path(), &base_daemon)).await;
        record_gate_failure_events(dir.path(), started.history.clone()).await;
        record_gate_log_copy_failure(started.history.clone()).await;
        record_gate_lock_wait_event(started.history.clone()).await;
        record_census_failure_event(started.history.clone()).await;
        // A run's request without a live credential is refused by the daemon's gate, the production path that
        // logs control_refused (crates/agent/src/daemon/access.rs).
        let refused = Request::new(
            RequestId(1),
            Client::Run { task: task(1) },
            Command::Status(StatusRequest { target: None }),
        );
        AccessGate::unguarded()
            .check(agent_core::decide::control::Listener::Control, &refused)
            .unwrap_err();
        {
            use agent_core::state::{DeliveryNotice, PendingInvestigationDelivery};
            use std::os::unix::fs::PermissionsExt;

            let bus = dir.path().join("refuse-investigation-delivery");
            std::fs::write(&bus, "#!/bin/sh\n[ \"$1\" = send ] || exit 1\nexit 3\n").unwrap();
            std::fs::set_permissions(&bus, std::fs::Permissions::from_mode(0o700)).unwrap();
            let mut state = pair_state();
            state.record_pending_investigation_delivery(PendingInvestigationDelivery {
                team: team_id(0),
                id: std::num::NonZeroU32::MIN,
                from_task: task(2),
                from_agent: "claude-2".parse().unwrap(),
                investigator: "inv-1".parse().unwrap(),
                notice: DeliveryNotice::Failed {
                    reason: "cannot answer".to_owned(),
                },
            });
            let daemon = Daemon::new(&state, Some(&bus));
            let (mut owner, _sinks) = daemon.bare_owner().await;
            owner.try_pending_investigation_deliveries().await.unwrap();
            assert_eq!(owner.parts.state.pending_investigation_deliveries().len(), 1);
            let run: RunId = "run-20261208-000003-cc33".parse().unwrap();
            std::fs::create_dir_all(daemon.home.run_dir(&task(2), &run)).unwrap();
            owner.reminders.offer(agent_runtime::run::serena::DueReminder {
                task: task(2),
                run,
                cli: agent_core::kinds::CliKind::Claude,
                searches: 40,
            });
            owner.deliver_waiting_reminders().await;
            assert_eq!(owner.reminders.take(), []);
        }
    })
    .with_subscriber(dispatch)
    .await;

    started.writer.close().unwrap();
    let logs = Reader::open(&path).unwrap().daemon_logs().unwrap();
    assert_owner_and_gate_failure_logs(&logs, &mut observed);
    assert_gate_log_copy_failure(&logs, &mut observed);
    let control = logs
        .iter()
        .find(|entry| entry.event() == LogEvent::ControlRefused)
        .expect("a refused run request must be recorded as control_refused");
    assert_eq!(control.level(), LogLevel::Warn);
    observed.insert(LogEvent::ControlRefused);
    let undelivered = logs
        .iter()
        .find(|entry| entry.event() == LogEvent::InvestigationUndelivered)
        .expect("a refused investigation delivery must be recorded");
    assert_eq!(undelivered.level(), LogLevel::Warn);
    assert_eq!(undelivered.team(), Some(&team_id(0)));
    assert_eq!(undelivered.fields()["id"], "1");
    assert_eq!(undelivered.fields()["to_task"], task(2).as_str());
    assert!(undelivered.fields()["error"].as_str().unwrap().contains("NotFound"));
    observed.insert(LogEvent::InvestigationUndelivered);
    let refused_reminder = logs
        .iter()
        .find(|entry| entry.event() == LogEvent::SerenaReminderRefused)
        .expect("a refused Serena reminder must be recorded");
    assert_eq!(refused_reminder.level(), LogLevel::Warn);
    assert_eq!(refused_reminder.task(), Some(&task(2)));
    assert_eq!(
        refused_reminder.run(),
        Some(&"run-20261208-000003-cc33".parse::<RunId>().unwrap())
    );
    assert!(
        refused_reminder.fields()["error"]
            .as_str()
            .unwrap()
            .contains("NotFound")
    );
    observed.insert(LogEvent::SerenaReminderRefused);

    let panic_path = dir.path().join("panic-history.db");
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "daemon::owner::rounds::daemon_log_tests::spawned_daemon_panic_child_process",
            "--nocapture",
        ])
        .env(SPAWNED_PANIC_DB, &panic_path)
        .output()
        .unwrap();
    assert!(output.status.success());
    let panic_logs = Reader::open(&panic_path).unwrap().daemon_logs().unwrap();
    let panic_row = panic_logs
        .iter()
        .find(|entry| entry.event() == LogEvent::DaemonPanicked)
        .expect("missing DaemonPanicked row");
    assert_eq!(panic_row.level(), LogLevel::Error);
    observed.insert(LogEvent::DaemonPanicked);
    super::daemon_log_cause_tests::record_named_daemon_causes(&mut observed).await;
    super::disk_tests::record_build_directory_removed(&mut observed).await;
    super::disk_tests::record_disk_reclaimed(&mut observed).await;
    record_verify_checkout_removed(&mut observed).await;
    super::github_waits_tests::record_github_step_events(&mut observed).await;
    super::delivery_restart_tests::record_delivery_closed_event(&mut observed).await;
    super::turn_limit_restart_tests::record_snapshot_events(&mut observed).await;
    super::last_step_tests::record_task_handed_over(&mut observed).await;
    super::last_step_tests::record_refusal_events(&mut observed).await;
    super::agent_slots_tests::record_task_waits_for_agent(&mut observed).await;
    super::worker_request_damaged_tests::record_worker_request_damaged(&mut observed).await;
    record_worker_request_recovery(&mut observed).await;
    record_shift_no_free_agent(&mut observed).await;
    super::solo_split_tests::record_split_refused_solo(&mut observed).await;
    super::plan_told_tests::record_plan_unreadable_told(&mut observed).await;
    crate::daemon::owner::plan::tests::record_plan_check_lock_busy(&mut observed).await;
    crate::daemon::owner::plan::tests::record_plan_check_not_judged(&mut observed).await;
    record_gate_plan_unreadable(&mut observed).await;
    super::itemless_work_tests::record_itemless_work_unpublished(&mut observed).await;
    super::coordinator_unpublished_tests::record_coordinator_work_unpublished(&mut observed).await;
    crate::daemon::owner::shift::bus_tests::record_members_traded(&mut observed).await;
    super::removal_tests::record_team_removed(&mut observed).await;
    super::serena_reminder_tests::record_serena_reminded(&mut observed).await;
    crate::daemon::owner::commit_reminder::tests::record_commit_events(&mut observed).await;
    crate::daemon::owner::context_reminder::tests::record_context_reminded(&mut observed).await;
    super::shares_tests::record_share_events(&mut observed).await;
    crate::daemon::owner::commit_reminder::tests::record_commit_cut(&mut observed).await;
    crate::daemon::owner::teams::tests::worker_wait::record_worker_wait_returned(&mut observed).await;
    super::worker_steps_tests::record_worker_step_events(&mut observed).await;
    super::seed_plan_tests::record_seed_plan_events(&mut observed).await;
    super::worker_steps_tests::record_worker_step_hand_back_event(&mut observed).await;
    crate::daemon::owner::worker_result::tests::record_worker_request_ended(&mut observed).await;
    crate::daemon::owner::worker_result::tests::record_worker_result_rated(&mut observed).await;
    super::item_branch_tests::record_worktree_switch_events(&mut observed).await;
    super::item_tip_tests::record_publish_off_branch(&mut observed).await;
    super::per_item_foreign_tests::record_publish_foreign_commits(&mut observed).await;
    super::checkpoints_tests::record_checkpoint_failed(&mut observed).await;
    record_no_tool_startup_events(&mut observed).await;
    super::investigations_tests::record_investigation_events(&mut observed).await;
    super::investigations_tests::record_investigation_failure_events(&mut observed).await;
    record_acceptance_copy_unread(&mut observed).await;
    super::merge_conflict_tests::record_merge_conflict_investigated(&mut observed).await;
    super::shares_tests::record_share_events(&mut observed).await;
    crate::daemon::owner::outside_round::tests::record_run_outside_round(&mut observed).await;
    super::commit_guard_event_tests::record_commit_guard_events(&mut observed).await;
    super::foreign_merge_event_tests::record_foreign_merge_refused(&mut observed).await;
    worker_guard_event_tests::record_worker_step_refused(&mut observed).await;
    record_excluded_not_on_bus(&mut observed).await;
    super::self_answer_tests::record_questions_self_answered(&mut observed).await;
    super::daemon_outages::record_daemon_outage(&mut observed).await;
    record_sandbox_events(&mut observed).await;
    reader_events::record_reader_events(&mut observed).await;
    bus_host_events::record_bus_host_failed(&mut observed).await;
    packed_refs_events::record_packed_refs_not_relocated(&mut observed).await;
    cli_settings_events::record_cli_settings_changed(&mut observed).await;
    super::base_ref_tests::record_base_ref_moved(&mut observed).await;
    git_boundary_events::record_git_boundary_refused(&mut observed).await;

    crate::daemon::owner::records_tests::record_records_moved(&mut observed).await;
    record_gate_dropped(&mut observed).await;
    record_member_finished_repeat(&mut observed).await;
    record_owner_busy(&mut observed).await;
    record_rules_entry_ignored(&mut observed).await;
    super::stages_after_merge_tests::record_stage_check_finished(&mut observed).await;
    record_run_limits_events(&mut observed).await;
    super::worker_quality_tests::record_worker_quality_events(&mut observed).await;
    super::security::record_security_check_events(&mut observed).await;
    super::security::record_security_check_skipped_events(&mut observed).await;
    super::security::record_security_check_ended_events(&mut observed).await;
    record_resource_device_missing(&mut observed).await;
    record_resource_lock_events(&mut observed).await;
    record_supervisor_request_events(&mut observed);
    room::record_room_posted(&mut observed).await;
    crate::daemon::owner::room::proposal_events_tests::record_proposal_events(&mut observed).await;

    let expected: BTreeSet<LogEvent> = LogEvent::ALL.iter().copied().collect();
    assert_eq!(
        observed, expected,
        "every LogEvent variant must be produced by a real production cause"
    );
}

/// Records one request on `supervisor.sock` through the daemon's access gate and checks its audit row.
fn record_supervisor_request_events(observed: &mut BTreeSet<LogEvent>) {
    let daemon = Daemon::new(&solo_state(), None);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let db = HistoryDb::open(&path, MaxTextBytes::default()).unwrap();
    let started = History::start(
        db,
        Setup {
            reporter: Arc::new(SilentReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    let layer = HistoryLayer::new(
        LogLevel::Debug,
        SharedClock::new(daemon.clock.clone()),
        Secrets::default(),
        Some(started.history.clone()),
    );
    let subscriber = tracing_subscriber::registry().with(layer);
    let request = Request::new(
        RequestId(1),
        Client::Cli,
        Command::Status(StatusRequest { target: None }),
    );
    tracing::subscriber::with_default(subscriber, || {
        let refused = AccessGate::unguarded()
            .check(agent_core::decide::control::Listener::Supervisor, &request)
            .unwrap_err();
        assert!(matches!(refused, agent_core::decide::control::Refusal::NotASupervisor));
    });
    started.writer.close().unwrap();
    let logs = Reader::open(&path).unwrap().daemon_logs().unwrap();
    let row = logs
        .iter()
        .find(|entry| entry.event() == LogEvent::SupervisorRequested)
        .expect("a supervisor socket request must be audited as supervisor_requested");
    assert_eq!(row.level(), LogLevel::Info);
    assert!(row.team().is_none() && row.task().is_none() && row.run().is_none());
    assert_eq!(row.fields().get("command"), Some(&json!("status")));
    assert_eq!(row.fields().get("outcome"), Some(&json!("refused_without_a_token")));
    assert!(row.fields().get("name").is_none());
    observed.insert(LogEvent::SupervisorRequested);
}

/// Provokes the `ExcludedNotOnBus` event: a member that reports `STATUS: EXCLUDED` while the bus does not show it excluded.
async fn record_excluded_not_on_bus(observed: &mut BTreeSet<LogEvent>) {
    let mut rig = Rig::new(
        &[
            investigator("inv-lead", "sleep"),
            normal("claude-1", "report-excluded"),
            investigator("inv-r1", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-r2", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        5,
        true,
    )
    .await;
    rig.wake_sleeping_teams();
    rig.start().await;
    let (_team, tasks) = rig
        .run(&["inv-lead", "claude-1"], ONE, MergeMode::Autopilot, Some("inv-lead"))
        .await;

    // Wait for the member to finish its run.
    rig.state_where("member to have ended run", |state| {
        state.find_task(&tasks[1]).is_some_and(|found| {
            found
                .member
                .runs()
                .last()
                .is_some_and(|run| matches!(run.state(), agent_core::state::RunState::Ended { .. }))
        })
    })
    .await;
    rig.stop().await.unwrap();

    let logs = Reader::open(&rig.home.history_file()).unwrap().daemon_logs().unwrap();
    let selected: Vec<_> = logs
        .iter()
        .filter(|row| matches!(row.event(), LogEvent::ExcludedNotOnBus))
        .collect();
    assert!(!selected.is_empty(), "ExcludedNotOnBus event was not produced");

    for row in &selected {
        assert_eq!(row.level(), LogLevel::Warn);
        observed.insert(LogEvent::ExcludedNotOnBus);
    }
}

/// Provokes both startup recovery events through a member's failed first run and failed fresh-session retry.
async fn record_no_tool_startup_events(observed: &mut BTreeSet<LogEvent>) {
    let mut rig = Rig::new(
        &[
            investigator("inv-lead", "sleep"),
            investigator("inv-r1", "sleep"),
            investigator("inv-r2", "sleep"),
            normal("claude-1", "fail,fail"),
        ],
        5,
        false,
    )
    .await;
    rig.start().await;
    let (team, tasks) = rig
        .run(&["inv-lead", "claude-1"], ONE, MergeMode::Autopilot, Some("inv-lead"))
        .await;
    let state = rig.status_is(&tasks[1], agent_core::status::TaskStatus::Failed).await;
    rig.stop().await.unwrap();

    let round = state.teams()[0].rounds()[0].id();
    let member = state.find_task(&tasks[1]).unwrap().member;
    assert_eq!(member.runs().len(), 2);
    let logs = Reader::open(&rig.home.history_file()).unwrap().daemon_logs().unwrap();
    let selected: Vec<_> = logs
        .iter()
        .filter(|row| matches!(row.event(), LogEvent::RunNoToolRetry | LogEvent::RunNoToolFailed))
        .collect();
    assert_eq!(selected.len(), 2);
    for ((row, run), (event, level)) in selected.iter().zip(member.runs()).zip([
        (LogEvent::RunNoToolRetry, LogLevel::Info),
        (LogEvent::RunNoToolFailed, LogLevel::Warn),
    ]) {
        assert_eq!(row.event(), event);
        assert_eq!(row.level(), level);
        assert_eq!(row.team(), Some(&team));
        assert_eq!(row.rounds(), std::slice::from_ref(round));
        assert_eq!(row.task(), Some(&tasks[1]));
        assert_eq!(row.run(), Some(run.id()));
        observed.insert(event);
    }
}

/// Records real recovery transitions under the history subscriber and checks their scope.
async fn record_worker_request_recovery(observed: &mut BTreeSet<LogEvent>) {
    let daemon = Daemon::new(&pair_state(), None);
    let scratch = tempfile::tempdir().unwrap();
    let path = scratch.path().join("history.db");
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
    let (team, run) = crate::daemon::owner::Owner::produce_recovery_log_events()
        .with_subscriber(dispatch)
        .await;
    started.writer.close().unwrap();
    let rows = Reader::open(&path).unwrap().daemon_logs().unwrap();
    for (event, count) in [
        (LogEvent::WorkerRequestRequeued, 3),
        (LogEvent::WorkerRequestReturned, 1),
    ] {
        let selected: Vec<_> = rows.iter().filter(|row| row.event() == event).collect();
        assert_eq!(selected.len(), count);
        for row in selected {
            assert_eq!(row.level(), LogLevel::Info);
            assert_eq!(row.team(), Some(&team));
            assert_eq!(row.task(), Some(&task(2)));
            assert_eq!(row.run(), Some(&run));
            assert_eq!(row.fields().get("request"), Some(&json!("H1")));
        }
        observed.insert(event);
    }
}

/// Exercises the blocked shift twice so exhaustive coverage also pins duplicate suppression.
async fn record_shift_no_free_agent(observed: &mut BTreeSet<LogEvent>) {
    let mut state = solo_state();
    let mut team = state.team_mut(&team_id(0)).unwrap();
    let round: RoundId = "round-20261115-090000-shft".parse().unwrap();
    let item = "1.1".parse().unwrap();
    team.open_round(round.clone(), Some(item), at(0)).unwrap();
    team.advance_item(
        item,
        ItemPhase::InProgress {
            assignee: "claude-1".parse().unwrap(),
            branch: "agents/codex-1/item-1-2".parse().unwrap(),
        },
    )
    .unwrap();
    team.advance_item(
        item,
        ItemPhase::InReview {
            pr: crate::fixtures::pr(1),
            reviews: Vec::new(),
        },
    )
    .unwrap();
    team.begin_run(
        &task(1),
        agent_core::state::NewRun {
            id: crate::fixtures::run(1),
            at: at(0),
            session: None,
            rounds: vec![round],
        },
    )
    .unwrap();
    let daemon = Daemon::new(&state, None);
    let mut config = std::fs::read_to_string(daemon.home.config_file()).unwrap();
    config.push_str("\n[limits]\nlead_shift_minutes = 120\n");
    std::fs::write(daemon.home.config_file(), config).unwrap();
    let (mut owner, _sinks) = daemon.bare_owner().await;
    daemon.clock.advance(time::Duration::minutes(120));
    let scratch = tempfile::tempdir().unwrap();
    let path = scratch.path().join("history.db");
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
        owner.check_lead_shifts().await.unwrap();
        owner.check_lead_shifts().await.unwrap();
    }
    .with_subscriber(dispatch)
    .await;
    started.writer.close().unwrap();
    let rows = Reader::open(&path).unwrap().daemon_logs().unwrap();
    let selected: Vec<_> = rows
        .iter()
        .filter(|row| row.event() == LogEvent::ShiftNoFreeAgent)
        .collect();
    assert_eq!(selected.len(), 1, "the second blocked shift check must not log again");
    let row = selected[0];
    assert_eq!(row.level(), LogLevel::Info);
    assert_eq!(row.task(), Some(&task(1)));
    assert_eq!(row.team(), None);
    assert_eq!(row.run(), None);
    assert_eq!(row.rounds(), []);
    assert_eq!(row.fields().get("holder"), Some(&json!("claude-1")));
    assert_eq!(row.fields().get("worked_minutes"), Some(&json!(120)));
    observed.insert(LogEvent::ShiftNoFreeAgent);
}

#[tokio::test]
async fn an_unreadable_gate_plan_records_one_scoped_warning_with_the_parser_error() {
    let mut observed = BTreeSet::new();
    record_gate_plan_unreadable(&mut observed).await;
    assert_eq!(observed, BTreeSet::from([LogEvent::GatePlanUnreadable]));
}

/// Records the gate warning through a real malformed-plan refusal.
async fn record_gate_plan_unreadable(observed: &mut BTreeSet<LogEvent>) {
    let daemon = Daemon::new(&solo_state(), None);
    let db = HistoryDb::open(&daemon.home.history_file(), MaxTextBytes::default()).unwrap();
    let started = History::start(
        db,
        Setup {
            reporter: Arc::new(SilentReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    let layer = HistoryLayer::new(
        LogLevel::Debug,
        SharedClock::new(daemon.clock.clone()),
        Secrets::default(),
        Some(started.history.clone()),
    );
    let dispatch = tracing::Dispatch::new(tracing_subscriber::registry().with(layer));
    let store = Arc::new(
        agent_runtime::store::StateStore::open(daemon.home.clone())
            .await
            .unwrap(),
    );
    let tree = daemon.home.worktree_dir(&crate::fixtures::repo(), &task(1));
    std::fs::create_dir_all(tree.join(".agent")).unwrap();
    std::fs::write(
        tree.join(".agent/plan.md"),
        "1. Work\n[>] 1.1 Fix\n    Files: /abs/path\n",
    )
    .unwrap();
    // There is no git repository: the plan refusal must happen before git inspection.
    let abs = |path: &Path| {
        path.to_str()
            .unwrap()
            .parse::<agent_core::config::AbsolutePath>()
            .unwrap()
    };
    let (events, _receiver) = tokio::sync::broadcast::channel(16);
    let (queue, waiting) = crate::daemon::gate::GateQueue::new();
    let shutdown = tokio_util::sync::CancellationToken::new();
    let parts = crate::daemon::gate::GateParts {
        store,
        clock: SharedClock::new(daemon.clock.clone()),
        events,
        agent_binary_dir: abs(Path::new("/opt/bin")),
        agent_path: vec![abs(Path::new("/usr/bin")), abs(Path::new("/bin"))],
        stop_grace: Duration::from_secs(1),
        lock_wait_limit: crate::daemon::gate::LOCK_WAIT_LIMIT,
    };
    let (reply, answer) = tokio::sync::oneshot::channel();
    queue
        .enqueue(crate::daemon::gate::GateJob {
            task: task(1),
            team: team_id(0),
            role: agent_core::kinds::Role::Solo,
            worktree: abs(&tree),
            command: agent_core::config::CommandLine::try_from(vec!["true".to_owned()]).unwrap(),
            checks: Vec::new(),
            timeout: Duration::from_secs(5),
            answered_at: None,
            cancel: tokio_util::sync::CancellationToken::new(),
            hold: None,
            reply,
        })
        .unwrap();
    let service = tokio::spawn(
        crate::daemon::gate::run_recorded(waiting, parts, started.history.clone(), shutdown.clone())
            .with_subscriber(dispatch),
    );
    let failure = answer.await.unwrap().unwrap_err();
    shutdown.cancel();
    service.await.unwrap();
    started.writer.close().unwrap();
    assert_eq!(failure.kind, agent_core::protocol::FailureKind::Refused);
    let logs = Reader::open(&daemon.home.history_file())
        .unwrap()
        .daemon_logs()
        .unwrap();
    let warnings: Vec<_> = logs
        .iter()
        .filter(|row| row.event().as_str() == "gate_plan_unreadable")
        .collect();
    assert_eq!(warnings.len(), 1, "{logs:?}");
    let row = warnings[0];
    assert_eq!(row.level(), LogLevel::Warn);
    assert_eq!(row.task(), Some(&task(1)));
    assert_eq!(row.team(), Some(&team_id(0)));
    assert!(
        row.fields()
            .get("error")
            .and_then(serde_json::Value::as_str)
            .unwrap()
            .contains("line 3")
    );
    assert!(!logs.iter().any(|row| row.event() == LogEvent::GateCannotStart));
    assert!(!daemon.home.gate_record_file(&task(1)).exists());
    observed.insert(LogEvent::GatePlanUnreadable);
}

#[path = "worker_guard_events.rs"]
mod worker_guard_event_tests;

/// Temporary workspace and engine inputs shared by [`record_sandbox_events`].
struct SandboxEventFixture {
    /// Temp directory kept alive for the duration of the fixture.
    _dir: tempfile::TempDir,
    /// Agents home holding `history.db` and task directories.
    home: agent_runtime::store::Home,
    /// Git worktree used as the run working directory.
    worktree: std::path::PathBuf,
    /// Directory containing fake `agent` and `claude` executables.
    bin_dir: std::path::PathBuf,
    /// Opened state store for the fixture home.
    store: Arc<agent_runtime::store::StateStore>,
    /// Loaded harness prompts for the fixture.
    texts: Arc<agent_runtime::harness_prompts::HarnessPrompts>,
    /// Configuration with `sandbox.mode = "writes"`.
    config: Arc<agent_core::config::Config>,
    /// Secrets setting a fake `HOME` and the `TMPDIR` of the runs, beside the home.
    secrets: Arc<agent_core::config::Secrets>,
}

impl SandboxEventFixture {
    async fn create() -> Self {
        use std::os::unix::fs::PermissionsExt as _;
        use std::str::FromStr as _;

        use agent_core::config::{AbsolutePath, Config, Language, Secrets};
        use agent_runtime::harness_prompts::HarnessPrompts;
        use agent_runtime::store::{Home, StateStore};

        // The home sits under the process's TMPDIR; the run's own TMPDIR is a sibling of it, as a sandboxed run refuses a
        // home that overlaps a writable place.
        let dir = tempfile::Builder::new()
            .prefix("ev-")
            .tempdir_in(std::env::temp_dir())
            .unwrap();
        let root = dir.path().canonicalize().unwrap();
        let home_root = root.join("h");
        let worktree = root.join("wt");
        let fake_home = root.join("fake-home");
        let run_temp = root.join("run-tmp");
        let bin_dir = root.join("bin");
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::create_dir_all(&fake_home).unwrap();
        std::fs::create_dir_all(&run_temp).unwrap();
        std::fs::create_dir_all(&bin_dir).unwrap();
        let git_init = std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(&worktree)
            .status()
            .unwrap();
        assert!(git_init.success());

        for name in ["agent", "claude"] {
            let path = bin_dir.join(name);
            std::fs::write(&path, "#!/usr/bin/env bash\necho 'STATUS: DONE'\n").unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let fake_cli = bin_dir.join("claude");
        let home = Home::new(&AbsolutePath::from_str(home_root.to_str().unwrap()).unwrap());
        let store = Arc::new(StateStore::open(home.clone()).await.unwrap());
        // A sandboxed claude run needs its CLI directory named by its account (item 4.1), beside the home and not under it.
        let claude_config = root.join("claude-config");
        std::fs::create_dir_all(&claude_config).unwrap();
        let config = Arc::new(
            Config::from_toml_str(&format!(
                "[sandbox]\nmode = \"writes\"\n[agents.claude-1]\ncli = \"claude\"\naccount = \"claude\"\n[accounts.claude]\nowner = \"claude\"\n[accounts.claude.env]\nCLAUDE_CONFIG_DIR = \"{}\"\n[tiers]\nnormal = [\"claude-1\"]\n[binaries]\nclaude = \"{}\"\n",
                claude_config.display(),
                fake_cli.display()
            ))
            .unwrap(),
        );
        let secrets = Arc::new(
            Secrets::parse(
                &format!(
                    "[agent_env]\nHOME = \"{}\"\nTMPDIR = \"{}\"\n",
                    fake_home.display(),
                    run_temp.display()
                ),
                0o600,
            )
            .unwrap(),
        );
        let prompts_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts");
        let texts = Arc::new(HarnessPrompts::load(&prompts_dir, &Language::default()).await.unwrap());
        Self {
            _dir: dir,
            home,
            worktree,
            bin_dir,
            store,
            texts,
            config,
            secrets,
        }
    }

    fn engine_parts(&self, clock: &SharedClock) -> agent_runtime::run::EngineParts {
        use std::num::NonZeroUsize;
        use std::str::FromStr as _;

        use agent_core::config::AbsolutePath;
        use agent_runtime::process::Supervisor;
        use agent_runtime::run::{EngineParts, RunTimings};

        EngineParts {
            store: Arc::clone(&self.store),
            texts: Arc::clone(&self.texts),
            config: Arc::clone(&self.config),
            secrets: Arc::clone(&self.secrets),
            supervisor: Supervisor::new(NonZeroUsize::new(2).unwrap()),
            clock: clock.clone(),
            local_offset: time::UtcOffset::UTC,
            timings: RunTimings {
                poll: Duration::from_millis(20),
                hang: Duration::from_secs(5),
                stop_grace: Duration::from_secs(5),
            },
            agent_binary_dir: AbsolutePath::from_str(self.bin_dir.to_str().unwrap()).unwrap(),
        }
    }

    fn job(&self, task: &str, run: &str, sess: &str) -> agent_runtime::run::RunJob {
        use std::collections::BTreeMap;
        use std::str::FromStr as _;

        use agent_core::cli::{RunMode, SessionId};
        use agent_core::config::{AbsolutePath, CliArgs};
        use agent_core::ids::{RunId, TaskId};
        use agent_core::kinds::CliKind;
        use agent_runtime::git::CommitIdentity;
        use agent_runtime::run::RunJob;

        RunJob {
            sandbox_profile: agent_runtime::run::SandboxProfile::Standard,
            task: TaskId::from_str(task).unwrap(),
            run: RunId::from_str(run).unwrap(),
            cli: CliKind::Claude,
            model: None,
            extra_args: CliArgs::default(),
            mode: RunMode::New {
                session_id: SessionId::from_str(sess).unwrap(),
            },
            prompt: "sandbox log event test".to_owned(),
            working_dir: AbsolutePath::from_str(self.worktree.to_str().unwrap()).unwrap(),
            identity: CommitIdentity::new("claude-1".to_owned(), "claude-1@example.com".to_owned(), None),
            mcp_servers: BTreeMap::new(),
            context: None,
            output: None,
        }
    }
}

mod bus_host_events;
mod cli_settings_events;
mod git_boundary_events;
mod packed_refs_events;
mod reader_events;

/// Provokes `SandboxApplied` and `SandboxUnavailable` through `RunEngine` with injected kernel probes.
async fn record_sandbox_events(observed: &mut BTreeSet<LogEvent>) {
    use std::str::FromStr as _;

    use agent_core::config::Secrets;
    use agent_core::ids::{RunId, TaskId};
    use agent_runtime::clock::SystemClock;
    use agent_runtime::run::{RunEngine, RunError};
    use agent_runtime::sandbox::{KernelSupport, LandlockCapabilities, SupportedScopes};
    use tokio_util::sync::CancellationToken;

    let fixture = SandboxEventFixture::create().await;
    let db = HistoryDb::open(&fixture.home.history_file(), MaxTextBytes::default()).unwrap();
    let started = History::start(
        db,
        Setup {
            reporter: Arc::new(SilentReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    let clock = SharedClock::new(SystemClock);
    let layer = HistoryLayer::new(
        LogLevel::Info,
        clock.clone(),
        Secrets::default(),
        Some(started.history.clone()),
    );
    let dispatch = tracing::Dispatch::new(tracing_subscriber::registry().with(layer));

    let unavailable_task = TaskId::from_str("task-20261209-100000-sb01").unwrap();
    let unavailable_run = RunId::from_str("run-20261209-100000-sb01").unwrap();
    let err = RunEngine::new(fixture.engine_parts(&clock))
        .with_kernel_support(KernelSupport::NoLandlock)
        .run(
            fixture.job(unavailable_task.as_str(), unavailable_run.as_str(), "sess-sb01"),
            &CancellationToken::new(),
        )
        .with_subscriber(dispatch.clone())
        .await
        .expect_err("NoLandlock must refuse to start");
    assert!(matches!(err, RunError::SandboxUnavailable { .. }));

    let applied_task = TaskId::from_str("task-20261209-100000-sb02").unwrap();
    let applied_run = RunId::from_str("run-20261209-100000-sb02").unwrap();
    let finished = RunEngine::new(fixture.engine_parts(&clock))
        .with_kernel_support(KernelSupport::Landlock(LandlockCapabilities {
            fs_write: true,
            fs_read: true,
            ioctl_dev: true,
            scopes: SupportedScopes {
                signals: true,
                abstract_sockets: true,
                unix_paths: false,
            },
        }))
        .run(
            fixture.job(applied_task.as_str(), applied_run.as_str(), "sess-sb02"),
            &CancellationToken::new(),
        )
        .with_subscriber(dispatch)
        .await
        .unwrap();
    drop(finished);

    started.writer.close().unwrap();
    let logs = Reader::open(&fixture.home.history_file())
        .unwrap()
        .daemon_logs()
        .unwrap();

    let unavailable_row = logs
        .iter()
        .find(|row| row.event() == LogEvent::SandboxUnavailable)
        .expect("missing SandboxUnavailable row");
    assert_eq!(unavailable_row.level(), LogLevel::Error);
    assert_eq!(unavailable_row.task(), Some(&unavailable_task));
    assert_eq!(unavailable_row.run(), Some(&unavailable_run));
    observed.insert(LogEvent::SandboxUnavailable);

    let applied_row = logs
        .iter()
        .find(|row| row.event() == LogEvent::SandboxApplied)
        .expect("missing SandboxApplied row");
    assert_eq!(applied_row.level(), LogLevel::Info);
    assert_eq!(applied_row.task(), Some(&applied_task));
    assert_eq!(applied_row.run(), Some(&applied_run));
    observed.insert(LogEvent::SandboxApplied);
}

/// Provokes `RunLimitsApplied`, `RunLimitsNotApplied`, and `RunCgroupFailed` through daemon cgroup setup and teardown.
async fn record_run_limits_events(observed: &mut BTreeSet<LogEvent>) {
    use std::str::FromStr as _;

    use agent_core::cgroup::RunLimits;
    use agent_core::config::{AbsolutePath, Notifications, Secrets};
    use agent_core::ids::{RunId, TaskId};
    use agent_runtime::clock::SystemClock;
    use agent_runtime::notify::Notifier;
    use agent_runtime::store::Home;

    let dir = tempfile::tempdir().unwrap();
    let home = Home::new(&AbsolutePath::from_str(dir.path().to_str().unwrap()).unwrap());
    let db = HistoryDb::open(&home.history_file(), MaxTextBytes::default()).unwrap();
    let started = History::start(
        db,
        Setup {
            reporter: Arc::new(SilentReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    let clock = SharedClock::new(SystemClock);
    let layer = HistoryLayer::new(
        LogLevel::Info,
        clock.clone(),
        Secrets::default(),
        Some(started.history.clone()),
    );
    let dispatch = tracing::Dispatch::new(tracing_subscriber::registry().with(layer));
    let notifier = Notifier::from_config(&Notifications::default(), &home, &Secrets::default());
    let limits = RunLimits {
        memory_max_mib: 0,
        cpu_percent: 0,
        tasks_max: 32,
    };

    let applied_base = dir.path().join("cg-ok");
    std::fs::create_dir_all(applied_base.join("daemon")).unwrap();
    std::fs::create_dir_all(applied_base.join("runs")).unwrap();
    let pid = std::process::id();
    std::fs::write(applied_base.join("cgroup.procs"), format!("{pid}\n")).unwrap();
    std::fs::write(applied_base.join("cgroup.controllers"), "pids\n").unwrap();
    std::fs::write(applied_base.join("cgroup.subtree_control"), "").unwrap();
    std::fs::write(applied_base.join("daemon/cgroup.procs"), "").unwrap();
    std::fs::write(applied_base.join("runs/cgroup.subtree_control"), "").unwrap();

    let prompts_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts");
    let texts =
        agent_runtime::harness_prompts::HarnessPrompts::load(&prompts_dir, &agent_core::config::Language::default())
            .await
            .expect("load harness prompts");
    let ctx = crate::daemon::RunLimitsContext {
        home: &home,
        clock: &clock,
        notifier: &notifier,
        texts: &texts,
        dispatch: &dispatch,
    };
    let tree = crate::daemon::apply_run_limits_on_base(&ctx, applied_base, pid, limits)
        .await
        .expect("fake base must apply");

    let not_applied_base = dir.path().join("cg-missing");
    let none = crate::daemon::apply_run_limits_on_base(&ctx, not_applied_base, pid, limits).await;
    assert!(none.is_none());

    let task = TaskId::from_str("task-20261218-100000-cg01").unwrap();
    let run = RunId::from_str("run-20261218-100000-cg01").unwrap();
    let run_cg = tree.create_run(&task, &run).unwrap();
    std::fs::write(run_cg.path().join("memory.events"), "oom_kill not_a_number\n").unwrap();
    std::fs::write(run_cg.path().join("cgroup.events"), "populated 0\n").unwrap();
    tracing::dispatcher::with_default(&dispatch, || {
        let _expected_rmdir_err = run_cg.finish();
    });

    started.writer.close().unwrap();
    let logs = Reader::open(&home.history_file()).unwrap().daemon_logs().unwrap();

    let applied_row = logs
        .iter()
        .find(|row| row.event() == LogEvent::RunLimitsApplied)
        .expect("missing RunLimitsApplied row");
    assert_eq!(applied_row.level(), LogLevel::Info);
    observed.insert(LogEvent::RunLimitsApplied);

    let not_applied_row = logs
        .iter()
        .find(|row| row.event() == LogEvent::RunLimitsNotApplied)
        .expect("missing RunLimitsNotApplied row");
    assert_eq!(not_applied_row.level(), LogLevel::Warn);
    observed.insert(LogEvent::RunLimitsNotApplied);

    let failed_row = logs
        .iter()
        .find(|row| row.event() == LogEvent::RunCgroupFailed)
        .expect("missing RunCgroupFailed row");
    assert_eq!(failed_row.level(), LogLevel::Warn);
    observed.insert(LogEvent::RunCgroupFailed);
}

/// Provokes `GateLogCopyFailed` through a real gate: the first gate of the task has a kept-copy name already taken,
/// so the daemon cannot create its copy of the step log, and the gate's outcome stays a failure.
async fn record_gate_log_copy_failure(history: History) {
    let gate_daemon = Daemon::new(&solo_state(), None);
    let gate_store = Arc::new(
        agent_runtime::store::StateStore::open(gate_daemon.home.clone())
            .await
            .unwrap(),
    );
    let (events_tx, _events_rx) = tokio::sync::broadcast::channel(16);
    let (gate_queue, gate_rx) = crate::daemon::gate::GateQueue::new();
    let gate_shutdown = tokio_util::sync::CancellationToken::new();
    let abs = |p: &Path| p.to_str().unwrap().parse::<agent_core::config::AbsolutePath>().unwrap();
    let gate_parts = crate::daemon::gate::GateParts {
        store: Arc::clone(&gate_store),
        clock: SharedClock::new(gate_daemon.clock.clone()),
        events: events_tx,
        agent_binary_dir: abs(Path::new("/opt/bin")),
        agent_path: vec![abs(Path::new("/usr/bin")), abs(Path::new("/bin"))],
        stop_grace: Duration::from_secs(1),
        lock_wait_limit: crate::daemon::gate::LOCK_WAIT_LIMIT,
    };
    let worktree = gate_daemon.home.worktree_dir(&crate::fixtures::repo(), &task(1));
    crate::recorded_worktree::create(&gate_daemon.home, &worktree, "fixture\n");
    for args in [
        &["config", "user.name", "Test"][..],
        &["config", "user.email", "test@example.com"][..],
        &["-c", "commit.gpgsign=false", "commit", "--allow-empty", "-qm", "init"][..],
    ] {
        assert!(
            std::process::Command::new("git")
                .args(args)
                .current_dir(&worktree)
                .status()
                .unwrap()
                .success()
        );
    }
    let taken = gate_daemon.home.task_dir(&task(1)).join("gate-1.rust-tests.log");
    std::fs::create_dir_all(gate_daemon.home.task_dir(&task(1))).unwrap();
    std::fs::write(&taken, "taken\n").unwrap();

    let script = "mkdir -p build/gate && printf 'hello\\n' > build/gate/rust-tests.log; exit 1";
    let command =
        agent_core::config::CommandLine::try_from(vec!["sh".to_owned(), "-c".to_owned(), script.to_owned()]).unwrap();
    let (reply, answer) = tokio::sync::oneshot::channel();
    gate_queue
        .enqueue(crate::daemon::gate::GateJob {
            task: task(1),
            team: team_id(0),
            role: agent_core::kinds::Role::Solo,
            worktree: abs(&worktree),
            command,
            checks: Vec::new(),
            timeout: Duration::from_secs(30),
            answered_at: None,
            cancel: tokio_util::sync::CancellationToken::new(),
            hold: None,
            reply,
        })
        .unwrap();
    // As in the other gate provocations: the daemon directory has no `agent` wrapper, so the gate judges its records only.
    let policy = agent_core::config::Config::from_toml_str(
        "[agents.codex]\ncli = \"codex\"\n[tiers]\nnormal = [\"codex\"]\n[verify]\nsandbox = false\n",
    )
    .unwrap();
    let gate_task = tokio::spawn(
        crate::daemon::gate::run_configured(
            gate_rx,
            gate_parts,
            history,
            crate::daemon::gate::GateConfiguration::from(&policy),
            gate_shutdown.clone(),
        )
        .with_subscriber(tracing::dispatcher::get_default(Clone::clone)),
    );
    let Reply::GateRecorded { record } = answer.await.unwrap().unwrap() else {
        panic!("the gate of the task answers with its record");
    };
    // The failed step log is not kept, but the gate's own outcome is still the failure of its script.
    assert_eq!(
        record.result.outcome,
        agent_core::state::GateOutcome::Failed {
            exit_code: std::num::NonZeroI32::new(1).expect("exit code"),
        }
    );
    gate_shutdown.cancel();
    gate_task.await.unwrap();
}

/// Checks that the copy failure was recorded as a warning of the task, with the step log it is about and the reason,
/// and counts the event as produced.
fn assert_gate_log_copy_failure(logs: &[agent_core::log::LogEntry], observed: &mut BTreeSet<LogEvent>) {
    let row = logs
        .iter()
        .find(|entry| entry.event() == LogEvent::GateLogCopyFailed)
        .expect("a step log that cannot be kept must be recorded as gate_log_copy_failed");
    assert_eq!(row.level(), LogLevel::Warn);
    assert_eq!(row.task(), Some(&task(1)));
    let path = row.fields().get("path").and_then(serde_json::Value::as_str);
    assert!(
        path.is_some_and(|path| path.ends_with("build/gate/rust-tests.log")),
        "the field path names the step log that was not kept: {path:?}"
    );
    let error = row.fields().get("error").and_then(serde_json::Value::as_str);
    assert!(
        error.is_some_and(|error| !error.is_empty()),
        "the field error gives the reason: {error:?}"
    );
    observed.insert(LogEvent::GateLogCopyFailed);
    let started = logs
        .iter()
        .find(|entry| entry.event() == LogEvent::GateStarted)
        .expect("a started gate must be recorded as gate_started");
    assert_eq!(started.level(), LogLevel::Info);
    assert_eq!(started.task(), Some(&task(1)));
    let head = started.fields().get("head").and_then(serde_json::Value::as_str);
    assert!(
        head.is_some_and(|head| !head.is_empty()),
        "the field head names the commit: {head:?}"
    );
    observed.insert(LogEvent::GateStarted);
    let finished = logs
        .iter()
        .find(|entry| entry.event() == LogEvent::GateFinished)
        .expect("a finished gate must be recorded as gate_finished");
    assert_eq!(finished.level(), LogLevel::Info);
    assert_eq!(finished.task(), Some(&task(1)));
    assert_eq!(finished.team(), Some(&team_id(0)));
    observed.insert(LogEvent::GateFinished);
}

/// A team state whose reviewer task 4 ran and ended with `DONE`.
fn ended_reviewer_state() -> agent_core::state::State {
    let mut state = crate::fixtures::team_state();
    let (_, mut reviewer) = state.find_task_mut(&task(4)).unwrap();
    reviewer
        .begin_run(crate::fixtures::run(4), crate::fixtures::at(1), None)
        .unwrap();
    reviewer
        .end_run(
            crate::fixtures::at(2),
            agent_core::state::RunEnd::Reported {
                outcome: agent_core::status::RunOutcome::Done,
            },
        )
        .unwrap();
    state
}

/// Provokes [`LogEvent::GateDropped`] by queuing a reviewer's gate whose run has ended in the shared state.
async fn record_gate_dropped(observed: &mut BTreeSet<LogEvent>) {
    use std::str::FromStr;

    use agent_core::config::{AbsolutePath, Secrets};
    use agent_core::history::MaxTextBytes;
    use agent_runtime::clock::SharedClock;
    use agent_runtime::history::{DEFAULT_QUEUE, History, HistoryDb, HistoryLayer, Reader, Setup, TracingReporter};
    use agent_runtime::store::Home;
    use tracing::instrument::WithSubscriber;
    use tracing_subscriber::layer::SubscriberExt;

    let abs = |path: &Path| AbsolutePath::from_str(path.to_str().unwrap()).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let home = Home::new(&abs(&dir.path().canonicalize().unwrap()));
    let store = Arc::new(agent_runtime::store::StateStore::open(home.clone()).await.unwrap());
    store.save(&ended_reviewer_state()).await.unwrap();

    let clock = crate::testing::ManualClock::new(crate::fixtures::at(0));
    let db = HistoryDb::open(&home.history_file(), MaxTextBytes::default()).unwrap();
    let started = History::start(
        db,
        Setup {
            reporter: Arc::new(TracingReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    let layer = HistoryLayer::new(
        LogLevel::Debug,
        SharedClock::new(clock.clone()),
        Secrets::default(),
        Some(started.history.clone()),
    );
    let dispatch = tracing::Dispatch::new(tracing_subscriber::registry().with(layer));
    let (gate_queue, gate_rx) = crate::daemon::gate::GateQueue::new();
    let (events, _unused) = tokio::sync::broadcast::channel(16);
    let gate_shutdown = tokio_util::sync::CancellationToken::new();
    let gate_parts = crate::daemon::gate::GateParts {
        store,
        clock: SharedClock::new(clock),
        events,
        agent_binary_dir: abs(dir.path()),
        agent_path: vec![abs(Path::new("/usr/bin")), abs(Path::new("/bin"))],
        stop_grace: Duration::from_secs(5),
        lock_wait_limit: crate::daemon::gate::LOCK_WAIT_LIMIT,
    };
    let (reply, answer) = tokio::sync::oneshot::channel();
    gate_queue
        .enqueue(crate::daemon::gate::GateJob {
            task: task(4),
            team: team_id(0),
            role: agent_core::kinds::Role::Reviewer,
            worktree: abs(&home.worktree_dir(&crate::fixtures::repo(), &task(4))),
            command: agent_core::config::CommandLine::try_from(vec!["true".to_owned()]).unwrap(),
            checks: Vec::new(),
            timeout: Duration::from_secs(30),
            answered_at: None,
            cancel: tokio_util::sync::CancellationToken::new(),
            hold: None,
            reply,
        })
        .unwrap();
    let policy = agent_core::config::Config::from_toml_str(
        "[agents.codex]\ncli = \"codex\"\n[tiers]\nnormal = [\"codex\"]\n[verify]\nsandbox = false\n",
    )
    .unwrap();
    let gate_task = tokio::spawn(
        crate::daemon::gate::run_configured(
            gate_rx,
            gate_parts,
            started.history.clone(),
            crate::daemon::gate::GateConfiguration::from(&policy),
            gate_shutdown.clone(),
        )
        .with_subscriber(dispatch),
    );
    let failure = answer
        .await
        .unwrap()
        .expect_err("an ended reviewer's gate must be dropped");
    assert_eq!(failure.kind, agent_core::protocol::FailureKind::Conflict);
    gate_shutdown.cancel();
    gate_task.await.unwrap();
    started.writer.close().unwrap();

    let logs = Reader::open(&home.history_file()).unwrap().daemon_logs().unwrap();
    let row = logs
        .iter()
        .find(|entry| entry.event() == LogEvent::GateDropped)
        .expect("a dropped reviewer gate must be recorded as gate_dropped");
    assert_eq!(row.level(), LogLevel::Info);
    assert_eq!(row.task(), Some(&task(4)));
    assert_eq!(row.team(), Some(&team_id(0)));
    observed.insert(LogEvent::GateDropped);
}

/// Provokes [`LogEvent::VerifyCheckoutRemoved`] by starting a daemon with a leftover checkout under `verify/<task>/`.
async fn record_verify_checkout_removed(observed: &mut BTreeSet<LogEvent>) {
    let mut daemon = Daemon::new(&solo_state(), None);
    let checkout = daemon
        .home
        .root()
        .join("verify")
        .join(task(1).as_str())
        .join("check-1-0");
    std::fs::create_dir_all(&checkout).unwrap();
    std::fs::write(checkout.join("file"), "checkout").unwrap();
    daemon.start().await;
    daemon.stop().await.unwrap();
    let logs = Reader::open(&daemon.home.history_file())
        .unwrap()
        .daemon_logs()
        .unwrap();
    let removed = logs
        .iter()
        .find(|row| row.event() == LogEvent::VerifyCheckoutRemoved)
        .expect("a leftover verify checkout removed at start must be recorded as verify_checkout_removed");
    assert_eq!(removed.level(), LogLevel::Info);
    assert_eq!(removed.task(), Some(&task(1)));
    assert_eq!(removed.fields().get("reason"), Some(&json!("startup")));
    observed.insert(removed.event());
}

/// Provokes [`LogEvent::OwnerBusy`]: a step of the owner that took 15 seconds is logged by the production
/// `note_busy` under a history layer, and the persisted warn row must name its step before the event counts.
async fn record_owner_busy(observed: &mut BTreeSet<LogEvent>) {
    use agent_core::state::Timestamp;
    use agent_runtime::history::TracingReporter;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let db = HistoryDb::open(&path, MaxTextBytes::default()).unwrap();
    let started = History::start(
        db,
        Setup {
            reporter: Arc::new(TracingReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    let daemon = Daemon::new(&solo_state(), None);
    let (owner, _sinks) = daemon.bare_owner().await;
    let layer = HistoryLayer::new(
        LogLevel::Debug,
        SharedClock::new(daemon.clock.clone()),
        Secrets::default(),
        Some(started.history.clone()),
    );
    let dispatch = tracing::Dispatch::new(tracing_subscriber::registry().with(layer));
    async {
        let step_started = Timestamp::now(&daemon.clock).unwrap();
        daemon.clock.advance(time::Duration::seconds(15));
        let step_ended = Timestamp::now(&daemon.clock).unwrap();
        owner.note_busy(crate::daemon::owner::busy::OwnerStep::Tick, step_started, step_ended);
    }
    .with_subscriber(dispatch)
    .await;
    started.writer.close().unwrap();

    let logs = Reader::open(&path).unwrap().daemon_logs().unwrap();
    let row = logs
        .iter()
        .find(|entry| entry.event() == LogEvent::OwnerBusy)
        .expect("a slow owner step must be recorded as owner_busy");
    assert_eq!(row.level(), LogLevel::Warn);
    assert_eq!(row.fields().get("step").and_then(|v| v.as_str()), Some("tick"));
    observed.insert(LogEvent::OwnerBusy);
}

/// Provokes [`LogEvent::RulesEntryIgnored`] by loading a home whose rules directory holds a non-`.toml` entry under a
/// history layer, and requires the persisted warn row to name the ignored path.
async fn record_rules_entry_ignored(observed: &mut BTreeSet<LogEvent>) {
    use agent_core::config::AbsolutePath;
    use agent_runtime::settings::Settings;
    use agent_runtime::store::Home;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let db = HistoryDb::open(&path, MaxTextBytes::default()).unwrap();
    let started = History::start(
        db,
        Setup {
            reporter: Arc::new(SilentReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    let home_dir = dir.path().join("home");
    std::fs::create_dir_all(home_dir.join("rules")).unwrap();
    std::fs::write(
        home_dir.join("agents.toml"),
        "[repos.example]\nbase_branch = \"main\"\ngate = [\"true\"]\n",
    )
    .unwrap();
    std::fs::write(home_dir.join("rules").join("notes.txt"), "notes").unwrap();
    let abs = AbsolutePath::try_from(home_dir.to_str().unwrap().to_owned()).unwrap();
    let home = Home::new(&abs);
    let daemon = Daemon::new(&solo_state(), None);
    let layer = HistoryLayer::new(
        LogLevel::Debug,
        SharedClock::new(daemon.clock.clone()),
        Secrets::default(),
        Some(started.history.clone()),
    );
    let dispatch = tracing::Dispatch::new(tracing_subscriber::registry().with(layer));
    async {
        Settings::load(&home).await.unwrap();
    }
    .with_subscriber(dispatch)
    .await;
    started.writer.close().unwrap();

    let logs = Reader::open(&path).unwrap().daemon_logs().unwrap();
    let row = logs
        .iter()
        .find(|entry| entry.event() == LogEvent::RulesEntryIgnored)
        .expect("an ignored rules entry must be recorded as rules_entry_ignored");
    assert_eq!(row.level(), LogLevel::Warn);
    assert!(
        row.fields()
            .get("path")
            .and_then(|value| value.as_str())
            .is_some_and(|path| path.ends_with("notes.txt")),
        "{row:?}"
    );
    observed.insert(LogEvent::RulesEntryIgnored);
}

/// Provokes the `ResourceDeviceMissing` event: a rules file declares a device that does not exist, and the daemon's
/// start checks it with the resources the settings load returns.
async fn record_resource_device_missing(observed: &mut BTreeSet<LogEvent>) {
    use agent_core::config::AbsolutePath;
    use agent_runtime::settings::Settings;
    use agent_runtime::store::Home;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let db = HistoryDb::open(&path, MaxTextBytes::default()).unwrap();
    let started = History::start(
        db,
        Setup {
            reporter: Arc::new(SilentReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    let home_dir = dir.path().join("home");
    std::fs::create_dir_all(home_dir.join("rules")).unwrap();
    std::fs::write(
        home_dir.join("agents.toml"),
        "[repos.example]\nbase_branch = \"main\"\ngate = [\"true\"]\n",
    )
    .unwrap();
    let device = dir.path().join("missing-device");
    std::fs::write(
        home_dir.join("rules").join("example.toml"),
        format!("[resources.rp2350]\ndevices = [\"{}\"]\n", device.display()),
    )
    .unwrap();
    let abs = AbsolutePath::try_from(home_dir.to_str().unwrap().to_owned()).unwrap();
    let home = Home::new(&abs);
    let daemon = Daemon::new(&solo_state(), None);
    let layer = HistoryLayer::new(
        LogLevel::Debug,
        SharedClock::new(daemon.clock.clone()),
        Secrets::default(),
        Some(started.history.clone()),
    );
    let dispatch = tracing::Dispatch::new(tracing_subscriber::registry().with(layer));
    let (_, _, _, resources) = Settings::load_with_config_and_rules_text(&home).await.unwrap();
    let unusable = crate::daemon::resources::check_devices(&resources, &dispatch).await;
    assert_eq!(unusable.len(), 1, "the missing device makes its resource unusable");
    started.writer.close().unwrap();

    let logs = Reader::open(&path).unwrap().daemon_logs().unwrap();
    let row = logs
        .iter()
        .find(|entry| entry.event() == LogEvent::ResourceDeviceMissing)
        .expect("a missing device must be recorded as resource_device_missing");
    assert_eq!(row.level(), LogLevel::Warn);
    observed.insert(LogEvent::ResourceDeviceMissing);
}

/// Controlled elapsed seconds used to verify `resource_released.held_seconds`.
const RESOURCE_HELD_SECONDS: i64 = 42;

/// Runs a resource command that waits until signalled, advancing `manual_clock` by [`RESOURCE_HELD_SECONDS`] while
/// the lock is held, and returns the joined command string.
async fn run_timed_resource_job(
    home: &agent_runtime::store::Home,
    worktree: &std::path::Path,
    task: TaskId,
    resource: &agent_core::config::CheckName,
    board: &Arc<crate::daemon::resources::Board>,
    manual_clock: &crate::testing::ManualClock,
    dispatch: tracing::Dispatch,
) -> String {
    let started_flag = worktree.join("started");
    let stop_flag = worktree.join("stop");
    let command = vec![
        "sh".to_owned(),
        "-c".to_owned(),
        "touch \"$1\"; while [ ! -f \"$2\" ]; do sleep 0.01; done".to_owned(),
        "sh".to_owned(),
        started_flag.to_str().unwrap().to_owned(),
        stop_flag.to_str().unwrap().to_owned(),
    ];
    let joined = command.join(" ");
    let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
    let job = crate::daemon::resource_run::Job {
        home: home.clone(),
        task,
        name: resource.clone(),
        command,
        worktree: worktree.to_path_buf(),
        sandboxed: false,
        board: Arc::clone(board),
        clock: SharedClock::new(manual_clock.clone()),
        reply: reply_tx,
    };
    let handle = tokio::spawn(agent_runtime::history::Scoped::new(
        crate::daemon::resource_run::run(job),
        dispatch,
    ));
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while !started_flag.is_file() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for timed resource job to start"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    manual_clock.advance(time::Duration::seconds(RESOURCE_HELD_SECONDS));
    std::fs::write(&stop_flag, "").unwrap();
    handle.await.unwrap();
    let reply = reply_rx.await.unwrap().unwrap();
    assert!(matches!(reply, agent_core::protocol::Reply::ResourceRun { .. }));
    joined
}

/// Runs a single unsandboxed `true` resource command under `dispatch` and asserts a `ResourceRun` reply.
async fn run_resource_job(
    home: &agent_runtime::store::Home,
    worktree: &std::path::Path,
    task: TaskId,
    resource: &agent_core::config::CheckName,
    board: &Arc<crate::daemon::resources::Board>,
    clock: &SharedClock,
    dispatch: tracing::Dispatch,
) {
    let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
    crate::daemon::resource_run::run(crate::daemon::resource_run::Job {
        home: home.clone(),
        task,
        name: resource.clone(),
        command: vec!["true".to_owned()],
        worktree: worktree.to_path_buf(),
        sandboxed: false,
        board: Arc::clone(board),
        clock: clock.clone(),
        reply: reply_tx,
    })
    .with_subscriber(dispatch)
    .await;
    let reply = reply_rx.await.unwrap().unwrap();
    assert!(matches!(reply, agent_core::protocol::Reply::ResourceRun { .. }));
}

/// Provokes `ResourceAcquired`, `ResourceReleased` (with `held_seconds`), and `ResourceWaitRefused` through
/// [`crate::daemon::resource_run::run`].
async fn record_resource_lock_events(observed: &mut BTreeSet<LogEvent>) {
    use std::collections::BTreeMap;

    use agent_core::config::{AbsolutePath, CheckName};
    use agent_core::decide::resources::{Caller, Limits, Use};
    use agent_runtime::store::Home;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let db = HistoryDb::open(&path, MaxTextBytes::default()).unwrap();
    let started = History::start(
        db,
        Setup {
            reporter: Arc::new(SilentReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    let home_dir = dir.path().join("home");
    let worktree = dir.path().join("worktree");
    std::fs::create_dir_all(&home_dir).unwrap();
    std::fs::create_dir_all(&worktree).unwrap();
    let abs = AbsolutePath::try_from(home_dir.to_str().unwrap().to_owned()).unwrap();
    let home = Home::new(&abs);
    let daemon = Daemon::new(&solo_state(), None);
    let clock = SharedClock::new(daemon.clock.clone());
    let layer = HistoryLayer::new(
        LogLevel::Debug,
        clock.clone(),
        Secrets::default(),
        Some(started.history.clone()),
    );
    let dispatch = tracing::Dispatch::new(tracing_subscriber::registry().with(layer));

    let resource = CheckName::try_from("rp2350".to_owned()).unwrap();
    let limits = Limits::new(Duration::from_secs(5), Duration::from_millis(50));
    let board = Arc::new(crate::daemon::resources::Board::new(
        BTreeMap::from([(resource.clone(), limits)]),
        BTreeMap::new(),
    ));
    let task_one = TaskId::try_from("task-20261119-091500-aaaa".to_owned()).unwrap();
    let task_two = TaskId::try_from("task-20261119-091500-bbbb".to_owned()).unwrap();
    std::fs::create_dir_all(home.task_dir(&task_one)).unwrap();

    // 1. Run a command under the lock while advancing the controlled clock: emits resource_acquired and
    //    resource_released with exact held_seconds.
    let expected_cmd = run_timed_resource_job(
        &home,
        &worktree,
        task_one.clone(),
        &resource,
        &board,
        &daemon.clock,
        dispatch.clone(),
    )
    .await;

    // 2. Hold the lock with task_one, then let task_two wait past its 50ms limit: emits resource_wait_refused.
    let at = agent_core::state::Timestamp::now(&clock).unwrap();
    board
        .acquire(
            &resource,
            Caller {
                task: task_one.clone(),
                what: Use::Command("hold".to_owned()),
                at,
            },
        )
        .unwrap();
    run_resource_job(&home, &worktree, task_two.clone(), &resource, &board, &clock, dispatch).await;
    board.release(&resource, &task_one, at).unwrap();
    started.writer.close().unwrap();

    let logs = Reader::open(&path).unwrap().daemon_logs().unwrap();
    assert_resource_lock_events(&logs, &task_one, &task_two, &expected_cmd);

    observed.insert(LogEvent::ResourceAcquired);
    observed.insert(LogEvent::ResourceReleased);
    observed.insert(LogEvent::ResourceWaitRefused);
}

/// Asserts that `logs` contains `resource_acquired`, `resource_released` (with exact `held_seconds`), and
/// `resource_wait_refused` with every documented field.
fn assert_resource_lock_events(
    logs: &[agent_core::log::LogEntry],
    task_one: &TaskId,
    task_two: &TaskId,
    expected_cmd: &str,
) {
    let acquired = logs
        .iter()
        .find(|entry| entry.event() == LogEvent::ResourceAcquired)
        .expect("acquiring a resource lock must record resource_acquired");
    assert_eq!(acquired.level(), LogLevel::Info);
    assert_eq!(acquired.task(), Some(task_one));
    assert_eq!(
        acquired.fields().get("resource").and_then(serde_json::Value::as_str),
        Some("rp2350")
    );
    assert_eq!(
        acquired.fields().get("command").and_then(serde_json::Value::as_str),
        Some(expected_cmd)
    );
    let released = logs
        .iter()
        .find(|entry| entry.event() == LogEvent::ResourceReleased)
        .expect("releasing a resource lock must record resource_released");
    assert_eq!(released.level(), LogLevel::Info);
    assert_eq!(released.task(), Some(task_one));
    assert_eq!(
        released.fields().get("resource").and_then(serde_json::Value::as_str),
        Some("rp2350")
    );
    assert_eq!(
        released
            .fields()
            .get("held_seconds")
            .and_then(serde_json::Value::as_u64),
        Some(u64::try_from(RESOURCE_HELD_SECONDS).unwrap()),
        "resource_released must record exact held_seconds: {:?}",
        released.fields()
    );
    let wait_refused = logs
        .iter()
        .find(|entry| entry.event() == LogEvent::ResourceWaitRefused)
        .expect("waiting past wait_minutes must record resource_wait_refused");
    assert_eq!(wait_refused.level(), LogLevel::Warn);
    assert_eq!(wait_refused.task(), Some(task_two));
    assert_eq!(
        wait_refused
            .fields()
            .get("resource")
            .and_then(serde_json::Value::as_str),
        Some("rp2350")
    );
    assert_eq!(
        wait_refused
            .fields()
            .get("wait_minutes")
            .and_then(serde_json::Value::as_u64),
        Some(0)
    );
}

/// Provokes [`LogEvent::MemberFinishedRepeat`] by running a member that reports DONE twice at the same branch tip.
async fn record_member_finished_repeat(observed: &mut BTreeSet<LogEvent>) {
    let mut rig = Rig::new(
        &[
            investigator("inv-lead", "sleep"),
            normal("claude-1", "done,done"),
            investigator("inv-r1", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-r2", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        5,
        true,
    )
    .await;
    rig.wake_sleeping_teams();
    rig.start().await;
    let (team, tasks) = rig
        .run(&["inv-lead", "claude-1"], ONE, MergeMode::Autopilot, Some("inv-lead"))
        .await;

    rig.state_where("first DONE to finish and wake the coordinator", |state| {
        let coordinator = state.find_task(&tasks[0]).unwrap().member;
        let member = state.find_task(&tasks[1]).unwrap().member;
        member.status() == agent_core::status::TaskStatus::Waiting
            && member.runs().len() == 1
            && coordinator.status() == agent_core::status::TaskStatus::Waiting
            && coordinator.runs().len() == 2
    })
    .await;

    let request = agent_core::protocol::SayRequest {
        target: Target::Task(tasks[1].clone()),
        text: agent_core::protocol::SayText::try_from("Please check once more.".to_owned()).unwrap(),
    };
    crate::Connection::connect(&rig.home.socket_file())
        .await
        .unwrap()
        .request(Client::Cli, Command::Say(request))
        .await
        .unwrap();

    rig.state_where("member to finish its second DONE at the same tip", |state| {
        let member = state.find_task(&tasks[1]).unwrap().member;
        member.status() == agent_core::status::TaskStatus::Waiting && member.runs().len() == 2
    })
    .await;
    rig.stop().await.unwrap();

    let logs = Reader::open(&rig.home.history_file()).unwrap().daemon_logs().unwrap();
    let row = logs
        .iter()
        .find(|entry| entry.event() == LogEvent::MemberFinishedRepeat)
        .expect("a repeat DONE at the same tip must be recorded as member_finished_repeat");
    assert_eq!(row.level(), LogLevel::Info);
    assert_eq!(row.team(), Some(&team));
    assert_eq!(row.task(), Some(&tasks[1]));
    observed.insert(LogEvent::MemberFinishedRepeat);
}

/// Records the names of the events that reach the subscriber, for the test of a warning that has no daemon history.
#[derive(Clone, Default)]
struct EventNames(Arc<Mutex<Vec<String>>>);

impl<S: tracing::Subscriber> Layer<S> for EventNames {
    fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
        /// The `event` field of one event, when it is a string.
        #[derive(Default)]
        struct Name(Option<String>);
        impl tracing::field::Visit for Name {
            fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
                if field.name() == "event" {
                    self.0 = Some(value.to_owned());
                }
            }
            fn record_debug(&mut self, _: &tracing::field::Field, _: &dyn std::fmt::Debug) {}
        }
        let mut name = Name::default();
        event.record(&mut name);
        if let Some(name) = name.0 {
            self.0.lock().unwrap().push(name);
        }
    }
}

/// Produces `acceptance_copy_unread`: the human's copy of a questions file that cannot be read (#842).
async fn record_acceptance_copy_unread(observed: &mut BTreeSet<LogEvent>) {
    use std::num::NonZeroU32;
    use std::str::FromStr;

    use agent_core::config::AbsolutePath;
    use agent_core::state::Findings;
    use agent_runtime::store::Home;

    let dir = tempfile::tempdir().unwrap();
    let home = Home::new(&AbsolutePath::from_str(dir.path().to_str().unwrap()).unwrap());
    let number = NonZeroU32::new(8).unwrap();
    let copy = home.questions_file(&task(1), number);
    // A directory where the copy should be: reading it fails, so the copy names nothing.
    std::fs::create_dir_all(&copy).unwrap();
    let names = EventNames::default();
    let _logged = tracing::subscriber::set_default(tracing_subscriber::registry().with(names.clone()));

    let acceptances = crate::daemon::owner::rounds::responses::read_human_acceptances(
        &home,
        &[(task(1), number)],
        &Findings::new(vec![]).unwrap(),
    )
    .await;

    assert_eq!(
        acceptances,
        agent_core::review_response::opinion::HumanAcceptances::default()
    );
    let names = names.0.lock().unwrap().clone();
    assert!(
        names.iter().any(|name| name == LogEvent::AcceptanceCopyUnread.as_str()),
        "{names:?}"
    );
    observed.insert(LogEvent::AcceptanceCopyUnread);
}

/// Provokes the recovery event through the owner's real timed wake path and persists its scope and wake count.
#[expect(
    clippy::too_many_lines,
    reason = "the approved real-path catalog helper keeps its isolated state, bus and history setup together"
)]
async fn record_round_nothing_woken(observed: &mut BTreeSet<LogEvent>) {
    use crate::daemon::owner::fixture::agentbus_binary;
    use agent_core::state::{NewRun, RunEnd};
    use agent_core::status::{RunOutcome, TaskStatus};
    use agent_runtime::agentbus::{BusTier, MemberState, NewMember, NewTeam};

    let mut state = crate::fixtures::team_state();
    let team = team_id(0);
    let round: RoundId = "round-20261119-090000-idle".parse().unwrap();
    {
        let mut found = state.team_mut(&team).unwrap();
        let item = "1.1".parse().unwrap();
        found.open_round(round.clone(), Some(item), at(10)).unwrap();
        found
            .advance_item(
                item,
                ItemPhase::InProgress {
                    assignee: "claude-1".parse().unwrap(),
                    branch: "agents/inv-opus/task-1-1.1".parse().unwrap(),
                },
            )
            .unwrap();
        found
            .begin_run(
                &task(1),
                NewRun {
                    id: crate::fixtures::run(1),
                    at: at(20),
                    session: None,
                    rounds: vec![round.clone()],
                },
            )
            .unwrap();
        let (_, mut lead) = found.find_mut(&task(1)).unwrap();
        lead.transition(TaskStatus::Running).unwrap();
        lead.end_run(
            at(30),
            RunEnd::Reported {
                outcome: RunOutcome::Done,
            },
        )
        .unwrap();
        lead.transition(TaskStatus::Done).unwrap();
        for number in [2, 3, 4] {
            let (_, mut member) = found.find_mut(&task(number)).unwrap();
            member.transition(TaskStatus::Running).unwrap();
            member.transition(TaskStatus::Waiting).unwrap();
        }
    }
    let daemon = Daemon::new(&state, Some(agentbus_binary()));
    let secrets = daemon.home.root().join("secrets.toml");
    std::fs::write(&secrets, "github_token = \"ghp_test_token_0123\"\n").unwrap();
    std::fs::set_permissions(&secrets, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts");
    let language = owner.parts.settings.config.language();
    let pulls = crate::daemon::owner::Pulls::new(
        Arc::new(
            agent_runtime::autopilot_prompts::AutopilotPrompts::load(&root, language)
                .await
                .unwrap(),
        ),
        Arc::new(
            agent_runtime::checks_prompts::ChecksPrompts::load(&root, language)
                .await
                .unwrap(),
        ),
        &owner.parts.settings,
    )
    .unwrap()
    .unwrap();
    owner.set_pulls(pulls);
    let found = owner.parts.state.team(&team).unwrap();
    let members = found
        .crew()
        .roster()
        .iter()
        .map(|(_, member)| {
            (
                member.agent().agent_name(),
                NewMember {
                    task: member.task().clone(),
                    branch: format!("agents/{}/work", member.agent().agent_name()).parse().unwrap(),
                    worktree: daemon.home.absolute_root().clone(),
                    tier: BusTier::Normal,
                    state: MemberState::Sleeping,
                    provider: None,
                },
            )
        })
        .collect();
    owner
        .parts
        .bus
        .team_create(&NewTeam {
            id: team.clone(),
            repo: found.repo().clone(),
            lead: Some("inv-opus".parse().unwrap()),
            members,
        })
        .await
        .unwrap();
    let path = daemon.home.history_file();
    let started = History::start(
        HistoryDb::open(&path, MaxTextBytes::default()).unwrap(),
        Setup {
            reporter: Arc::new(SilentReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    let layer = HistoryLayer::new(
        LogLevel::Debug,
        SharedClock::new(daemon.clock.clone()),
        Secrets::default(),
        Some(started.history.clone()),
    );
    async {
        owner
            .wake_nothing_rounds(&team, &owner.round_waits(&team))
            .await
            .unwrap();
        daemon.clock.advance(time::Duration::seconds(300));
        owner
            .wake_nothing_rounds(&team, &owner.round_waits(&team))
            .await
            .unwrap();
    }
    .with_subscriber(tracing_subscriber::registry().with(layer))
    .await;
    started.writer.close().unwrap();
    let rows = Reader::open(&path).unwrap().daemon_logs().unwrap();
    let row = rows
        .iter()
        .find(|row| row.event() == LogEvent::RoundNothingWoken)
        .unwrap();
    assert_eq!(row.level(), LogLevel::Warn);
    assert_eq!(row.team(), Some(&team));
    assert_eq!(row.task(), Some(&task(2)));
    assert_eq!(row.rounds(), std::slice::from_ref(&round));
    assert_eq!(row.fields().get("count"), Some(&json!(1)));
    observed.insert(LogEvent::RoundNothingWoken);
}
