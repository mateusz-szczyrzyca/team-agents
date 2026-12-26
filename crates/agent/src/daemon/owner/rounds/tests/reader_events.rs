//! Records reader warnings through profile selection and sandbox preparation without starting a CLI.

use std::collections::BTreeSet;
use std::str::FromStr as _;
use std::sync::Arc;

use agent_core::config::{Config, Secrets, SecurityLevel};
use agent_core::history::MaxTextBytes;
use agent_core::ids::{RunId, TaskId};
use agent_core::kinds::CliKind;
use agent_core::log::{LogEntry, LogEvent, LogLevel};
use agent_runtime::agentbus::InvestigationKind;
use agent_runtime::clock::{SharedClock, SystemClock};
use agent_runtime::git::CommitIdentity;
use agent_runtime::history::{DEFAULT_QUEUE, History, HistoryDb, HistoryLayer, Reader, Setup};
use agent_runtime::run::{EngineParts, RunEngine, RunError, SandboxProfile};
use agent_runtime::sandbox::KernelSupport;
use tokio_util::sync::CancellationToken;
use tracing::instrument::WithSubscriber;
use tracing_subscriber::layer::SubscriberExt;

use super::{SandboxEventFixture, SilentReporter};

/// The configured missing name is independent of which Codex helpers exist on the host.
const MISSING_PROGRAM: &str = "reader-event-no-such-program";

/// Provokes both reader warnings using their production paths and verifies persisted scope and fields.
pub(super) async fn record_reader_events(observed: &mut BTreeSet<LogEvent>) {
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
    let task = TaskId::from_str("task-20261226-100000-rd01").unwrap();
    let run = RunId::from_str("run-20261226-100000-rd01").unwrap();
    let split = InvestigationKind::Split {
        item: "1.1".parse().unwrap(),
    };
    tracing::dispatcher::with_default(&dispatch, || {
        assert_eq!(
            SandboxProfile::for_run(&task, SecurityLevel::Strict, CliKind::Claude, Some(&split)),
            SandboxProfile::Standard
        );
    });
    let mut job = fixture.job(task.as_str(), run.as_str(), "sess-rd01");
    job.cli = CliKind::Codex;
    job.identity = CommitIdentity::new("codex-1".to_owned(), "codex-1@example.com".to_owned(), None);
    job.sandbox_profile = SandboxProfile::for_run(&task, SecurityLevel::Strict, CliKind::Codex, Some(&split));
    let err = RunEngine::new(reader_parts(&fixture, &clock))
        .with_kernel_support(KernelSupport::NoLandlock)
        .run(job, &CancellationToken::new())
        .with_subscriber(dispatch)
        .await
        .expect_err("NoLandlock stops preparation before starting the fake CLI");
    assert!(matches!(err, RunError::SandboxUnavailable { .. }), "{err:?}");
    started.writer.close().unwrap();
    let logs = Reader::open(&fixture.home.history_file())
        .unwrap()
        .daemon_logs()
        .unwrap();
    assert_reader_events(&logs, &task, &run);
    observed.extend([LogEvent::StrictReaderSkipped, LogEvent::ReaderProgramMissing]);
}

/// Builds a strict Codex account with a fake executable and a uniquely absent reader program.
fn reader_parts(fixture: &SandboxEventFixture, clock: &SharedClock) -> EngineParts {
    let codex_state = fixture.worktree.parent().unwrap().join("codex-state");
    std::fs::create_dir_all(&codex_state).unwrap();
    let config = Config::from_toml_str(&format!(
        "[sandbox]\nmode = \"full\"\n\
         [security]\nlevel = \"strict\"\nreader_programs = [\"{MISSING_PROGRAM}\"]\n\
         [agents.codex-1]\ncli = \"codex\"\naccount = \"codex\"\n\
         [accounts.codex]\nowner = \"codex\"\n\
         [accounts.codex.env]\nCODEX_HOME = \"{}\"\n\
         [tiers]\nnormal = [\"codex-1\"]\n\
         [binaries]\ncodex = \"{}\"\n",
        codex_state.display(),
        fixture.bin_dir.join("claude").display(),
    ))
    .unwrap();
    let mut parts = fixture.engine_parts(clock);
    parts.config = Arc::new(config);
    parts
}

/// Checks exact warning cardinality for the selected causes, leaving host-dependent missing helpers unconstrained.
fn assert_reader_events(logs: &[LogEntry], task: &TaskId, run: &RunId) {
    let skipped: Vec<_> = logs
        .iter()
        .filter(|row| row.event() == LogEvent::StrictReaderSkipped)
        .collect();
    assert_eq!(skipped.len(), 1);
    assert_eq!(skipped[0].level(), LogLevel::Warn);
    assert_eq!(skipped[0].task(), Some(task));
    assert_eq!(skipped[0].fields().get("cli"), Some(&serde_json::json!("claude")));
    assert_eq!(
        skipped[0].fields().get("reason"),
        Some(&serde_json::json!("unsupported_cli"))
    );
    let missing: Vec<_> = logs
        .iter()
        .filter(|row| {
            row.event() == LogEvent::ReaderProgramMissing
                && row.fields().get("program") == Some(&serde_json::json!(MISSING_PROGRAM))
        })
        .collect();
    assert_eq!(missing.len(), 1);
    assert_eq!(missing[0].level(), LogLevel::Warn);
    assert_eq!(missing[0].task(), Some(task));
    assert_eq!(missing[0].run(), Some(run));
}

#[tokio::test]
async fn reader_warning_production_causes_are_recorded_with_scope_and_fields() {
    let mut observed = BTreeSet::new();
    record_reader_events(&mut observed).await;
    assert_eq!(
        observed,
        BTreeSet::from([LogEvent::StrictReaderSkipped, LogEvent::ReaderProgramMissing])
    );
}
