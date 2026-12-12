//! Provokes `GitBoundaryRefused` through `TaskGit` when a task worktree has no creation record.

use std::collections::BTreeSet;
use std::str::FromStr as _;
use std::sync::Arc;

use agent_core::config::{AbsolutePath, Secrets};
use agent_core::history::MaxTextBytes;
use agent_core::ids::TaskId;
use agent_core::log::{LogEvent, LogLevel};
use agent_runtime::clock::{SharedClock, SystemClock};
use agent_runtime::git::task::TaskGit;
use agent_runtime::git::{CommitIdentity, Revision};
use agent_runtime::history::{DEFAULT_QUEUE, History, HistoryDb, HistoryLayer, Reader, Setup};
use agent_runtime::store::Home;
use tracing::instrument::WithSubscriber;
use tracing_subscriber::layer::SubscriberExt;

use super::SilentReporter;

/// Records `GitBoundaryRefused` by running a bound task Git command on a worktree without a creation record.
pub(super) async fn record_git_boundary_refused(observed: &mut BTreeSet<LogEvent>) {
    let root = tempfile::tempdir().unwrap();
    let home = Home::new(&AbsolutePath::from_str(root.path().to_str().unwrap()).unwrap());
    let task = TaskId::from_str("task-20261211-140113-gb01").unwrap();
    let worktree_path = home.worktrees_dir().join("repo").join(task.as_str());
    std::fs::create_dir_all(&worktree_path).unwrap();
    let worktree = AbsolutePath::from_str(worktree_path.to_str().unwrap()).unwrap();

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
    let layer = HistoryLayer::new(LogLevel::Info, clock, Secrets::default(), Some(started.history.clone()));
    let dispatch = tracing::Dispatch::new(tracing_subscriber::registry().with(layer));

    let factory = TaskGit::new(home.clone());
    let git = factory.git(
        &task,
        &worktree,
        CommitIdentity::new("Test".into(), "test@example.com".into(), None),
    );
    let result = git.rev_parse(&Revision::Head).with_subscriber(dispatch).await;
    assert!(result.is_err(), "missing creation record must refuse Git: {result:?}");

    started.writer.close().unwrap();
    let logs = Reader::open(&home.history_file()).unwrap().daemon_logs().unwrap();
    let row = logs
        .iter()
        .find(|row| row.event() == LogEvent::GitBoundaryRefused)
        .expect("missing GitBoundaryRefused row");
    assert_eq!(row.level(), LogLevel::Warn);
    assert_eq!(row.task(), Some(&task));
    observed.insert(LogEvent::GitBoundaryRefused);
}
