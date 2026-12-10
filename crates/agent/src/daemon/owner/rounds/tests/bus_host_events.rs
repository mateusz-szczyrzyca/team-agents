//! Provokes `BusHostFailed` through the daemon's real hosted-bus launch, with a bus input that cannot be prepared.

use std::collections::BTreeSet;
use std::str::FromStr as _;
use std::sync::Arc;

use agent_core::cli::McpServerKind;
use agent_core::config::{CommandLine, SandboxMode, Secrets};
use agent_core::history::MaxTextBytes;
use agent_core::ids::{RunId, TaskId};
use agent_core::log::{LogEvent, LogLevel};
use agent_runtime::clock::SharedClock;
use agent_runtime::history::{DEFAULT_QUEUE, History, HistoryDb, HistoryLayer, Reader, Setup};
use tokio_util::sync::CancellationToken;
use tracing::instrument::WithSubscriber;
use tracing_subscriber::layer::SubscriberExt;

use super::{SandboxEventFixture, SilentReporter};
use crate::daemon::bus_host::{HostError, Prepared, launch};

/// Records `BusHostFailed` by launching a sandboxed run whose hosted bus inputs are missing, and
/// checks that the run goes on without the bus.
pub(super) async fn record_bus_host_failed(observed: &mut BTreeSet<LogEvent>) {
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
    let layer = HistoryLayer::new(
        LogLevel::Info,
        SharedClock::new(agent_runtime::clock::SystemClock),
        Secrets::default(),
        Some(started.history.clone()),
    );
    let dispatch = tracing::Dispatch::new(tracing_subscriber::registry().with(layer));

    let task = TaskId::from_str("task-20261209-100000-bh01").unwrap();
    let run = RunId::from_str("run-20261209-100000-bh01").unwrap();
    let mut job = fixture.job(task.as_str(), run.as_str(), "sess-bh01");
    job.mcp_servers.insert(
        McpServerKind::Agentbus,
        CommandLine::try_from(vec!["agentbus".to_owned(), "serve".to_owned()]).unwrap(),
    );
    let prepared: Result<Prepared, HostError> = Err(HostError::File(std::io::Error::other("bus program is missing")));
    let host = launch(
        &mut job,
        SandboxMode::Full,
        &prepared,
        &fixture.home,
        &CancellationToken::new(),
        &std::sync::Mutex::default(),
    )
    .with_subscriber(dispatch)
    .await
    .unwrap();
    assert!(host.is_none(), "a run whose bus cannot be hosted starts without a bus");

    started.writer.close().unwrap();
    let logs = Reader::open(&fixture.home.history_file())
        .unwrap()
        .daemon_logs()
        .unwrap();
    let row = logs
        .iter()
        .find(|row| row.event() == LogEvent::BusHostFailed)
        .expect("missing BusHostFailed row");
    assert_eq!(row.level(), LogLevel::Error);
    assert_eq!(row.task(), Some(&task));
    assert_eq!(row.run(), Some(&run));
    observed.insert(LogEvent::BusHostFailed);
}
