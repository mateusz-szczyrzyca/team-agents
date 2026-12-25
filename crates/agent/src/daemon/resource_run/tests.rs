use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use agent_core::config::{AbsolutePath, CheckName, Secrets};
use agent_core::decide::resources::{Acquisition, Caller, Limits, Use};
use agent_core::history::MaxTextBytes;
use agent_core::ids::TaskId;
use agent_core::log::{LogEvent, LogLevel};
use agent_core::state::Timestamp;
use agent_runtime::clock::SharedClock;
use agent_runtime::history::{
    DEFAULT_QUEUE, History, HistoryDb, HistoryLayer, Problem, Reader, Reporter, Scoped, Setup, Writer,
};
use agent_runtime::store::Home;
use tokio::sync::oneshot;
use tracing_subscriber::layer::SubscriberExt;

use super::{Job, leave_or_release, run};
use crate::daemon::resources::Board;
use crate::fixtures::at;
use crate::testing::ManualClock;

/// Discards history writer errors in unit tests.
#[derive(Debug)]
struct SilentReporter;

impl Reporter for SilentReporter {
    fn report(&self, _problem: &Problem) {}
}

/// Shared fixture for `resource_run` unit tests.
struct Fixture {
    /// Temporary directory holding history DB, home, and worktree.
    _dir: tempfile::TempDir,
    /// Path to the SQLite history database.
    db_path: std::path::PathBuf,
    /// Started history writer; closed before reading logs.
    writer: Writer,
    /// Daemon home layout.
    home: Home,
    /// Task worktree directory.
    worktree: std::path::PathBuf,
    /// Controllable clock.
    manual_clock: ManualClock,
    /// Shared clock wrapping `manual_clock`.
    clock: SharedClock,
    /// Tracing dispatcher wired to the history layer.
    dispatch: tracing::Dispatch,
    /// Declared resource name (`rp2350`).
    resource: CheckName,
    /// Resource lock board.
    board: Arc<Board>,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("history.db");
        let db = HistoryDb::open(&db_path, MaxTextBytes::default()).unwrap();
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
        let manual_clock = ManualClock::new(at(0));
        let clock = SharedClock::new(manual_clock.clone());
        let layer = HistoryLayer::new(
            LogLevel::Debug,
            clock.clone(),
            Secrets::default(),
            Some(started.history.clone()),
        );
        let dispatch = tracing::Dispatch::new(tracing_subscriber::registry().with(layer));
        let resource = CheckName::try_from("rp2350".to_owned()).unwrap();
        let limits = Limits::new(Duration::from_secs(60), Duration::from_secs(60));
        let board = Arc::new(Board::new(
            BTreeMap::from([(resource.clone(), limits)]),
            BTreeMap::new(),
        ));
        Self {
            _dir: dir,
            db_path,
            writer: started.writer,
            home,
            worktree,
            manual_clock,
            clock,
            dispatch,
            resource,
            board,
        }
    }
}

#[tokio::test]
async fn aborting_running_job_releases_lock_and_records_resource_released_with_held_seconds() {
    let fixture = Fixture::new();
    let task_one = TaskId::try_from("task-20261225-080000-aaaa".to_owned()).unwrap();
    let task_two = TaskId::try_from("task-20261225-080000-bbbb".to_owned()).unwrap();
    std::fs::create_dir_all(fixture.home.task_dir(&task_one)).unwrap();

    let started_flag = fixture.worktree.join("started");
    let (reply_tx, _reply_rx) = oneshot::channel();
    let job = Job {
        home: fixture.home.clone(),
        task: task_one.clone(),
        name: fixture.resource.clone(),
        command: vec![
            "sh".to_owned(),
            "-c".to_owned(),
            "touch \"$1\"; exec sleep 60".to_owned(),
            "sh".to_owned(),
            started_flag.to_str().unwrap().to_owned(),
        ],
        worktree: fixture.worktree.clone(),
        sandboxed: false,
        board: Arc::clone(&fixture.board),
        clock: fixture.clock.clone(),
        reply: reply_tx,
    };

    let handle = tokio::spawn(Scoped::new(run(job), fixture.dispatch.clone()));
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while !started_flag.is_file() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for resource command to start"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    fixture.manual_clock.advance(time::Duration::seconds(17));
    handle.abort();
    let join_err = handle.await.expect_err("aborted task must end cancelled");
    assert!(join_err.is_cancelled());

    let now = Timestamp::now(&fixture.clock).unwrap();
    let acq = fixture
        .board
        .acquire(
            &fixture.resource,
            Caller {
                task: task_two,
                what: Use::Command("true".to_owned()),
                at: now,
            },
        )
        .unwrap();
    assert!(
        matches!(acq, Acquisition::Holds),
        "lock must be free after abort, got {acq:?}"
    );

    fixture.writer.close().unwrap();
    let logs = Reader::open(&fixture.db_path).unwrap().daemon_logs().unwrap();
    let released = logs
        .iter()
        .find(|entry| entry.event() == LogEvent::ResourceReleased)
        .expect("aborting a running resource job must record resource_released");
    assert_eq!(released.level(), LogLevel::Info);
    assert_eq!(released.task(), Some(&task_one));
    assert_eq!(
        released.fields().get("resource").and_then(serde_json::Value::as_str),
        Some("rp2350")
    );
    assert_eq!(
        released
            .fields()
            .get("held_seconds")
            .and_then(serde_json::Value::as_u64),
        Some(17)
    );
}

#[test]
fn leave_or_release_does_not_record_resource_released_for_promoted_waiter() {
    let fixture = Fixture::new();
    let task_one = TaskId::try_from("task-20261225-080000-aaaa".to_owned()).unwrap();
    let task_two = TaskId::try_from("task-20261225-080000-bbbb".to_owned()).unwrap();
    let task_three = TaskId::try_from("task-20261225-080000-cccc".to_owned()).unwrap();
    let now = Timestamp::now(&fixture.clock).unwrap();

    assert!(matches!(
        fixture
            .board
            .acquire(
                &fixture.resource,
                Caller {
                    task: task_one.clone(),
                    what: Use::Command("hold".to_owned()),
                    at: now,
                },
            )
            .unwrap(),
        Acquisition::Holds
    ));
    assert!(matches!(
        fixture
            .board
            .acquire(
                &fixture.resource,
                Caller {
                    task: task_two.clone(),
                    what: Use::Command("wait".to_owned()),
                    at: now,
                },
            )
            .unwrap(),
        Acquisition::Waits { .. }
    ));
    // Releasing task_one promotes task_two before task_two ever logs resource_acquired.
    fixture.board.release(&fixture.resource, &task_one, now).unwrap();

    let (reply_tx, _reply_rx) = oneshot::channel();
    let job = Job {
        home: fixture.home.clone(),
        task: task_two,
        name: fixture.resource.clone(),
        command: vec!["wait".to_owned()],
        worktree: fixture.worktree.clone(),
        sandboxed: false,
        board: Arc::clone(&fixture.board),
        clock: fixture.clock.clone(),
        reply: reply_tx,
    };

    tracing::dispatcher::with_default(&fixture.dispatch, || {
        leave_or_release(&job, now);
    });

    // Lock must be free for task_three.
    assert!(matches!(
        fixture
            .board
            .acquire(
                &fixture.resource,
                Caller {
                    task: task_three,
                    what: Use::Command("next".to_owned()),
                    at: now,
                },
            )
            .unwrap(),
        Acquisition::Holds
    ));

    fixture.writer.close().unwrap();
    let logs = Reader::open(&fixture.db_path).unwrap().daemon_logs().unwrap();
    assert!(
        !logs.iter().any(|entry| entry.event() == LogEvent::ResourceReleased),
        "promoted waiter that never acquired must not log resource_released: {logs:?}"
    );
}
