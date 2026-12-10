//! Provokes `PackedRefsNotRelocated` through `RunEngine` when `packed-refs.lock` is held.

use std::collections::BTreeSet;
use std::str::FromStr as _;
use std::sync::Arc;

use agent_core::config::Secrets;
use agent_core::history::MaxTextBytes;
use agent_core::ids::{RunId, TaskId};
use agent_core::log::{LogEvent, LogLevel};
use agent_runtime::clock::{SharedClock, SystemClock};
use agent_runtime::history::{DEFAULT_QUEUE, History, HistoryDb, HistoryLayer, Reader, Setup};
use agent_runtime::run::RunEngine;
use agent_runtime::sandbox::{KernelSupport, LandlockCapabilities, SupportedScopes};
use tokio_util::sync::CancellationToken;
use tracing::instrument::WithSubscriber;
use tracing_subscriber::layer::SubscriberExt;

use super::{SandboxEventFixture, SilentReporter};

/// Records `PackedRefsNotRelocated` by launching a sandboxed run while `<common>/packed-refs.lock`
/// exists, and verifies the run still succeeds.
pub(super) async fn record_packed_refs_not_relocated(observed: &mut BTreeSet<LogEvent>) {
    let fixture = SandboxEventFixture::create().await;
    let git_dir = fixture.worktree.join(".git");
    std::fs::write(
        git_dir.join("packed-refs"),
        "# pack-refs with: peeled fully-peeled sorted \n",
    )
    .unwrap();
    std::fs::write(git_dir.join("packed-refs.lock"), "").unwrap();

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

    let task = TaskId::from_str("task-20261209-100000-pr01").unwrap();
    let run = RunId::from_str("run-20261209-100000-pr01").unwrap();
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
            fixture.job(task.as_str(), run.as_str(), "sess-pr01"),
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
    let row = logs
        .iter()
        .find(|row| row.event() == LogEvent::PackedRefsNotRelocated)
        .expect("missing PackedRefsNotRelocated row");
    assert_eq!(row.level(), LogLevel::Warn);
    assert_eq!(row.task(), Some(&task));
    assert_eq!(row.run(), Some(&run));
    observed.insert(LogEvent::PackedRefsNotRelocated);
}
