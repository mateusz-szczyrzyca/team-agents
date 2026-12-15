//! Produces `CliSettingsChanged` through the owner's real sandboxed-run completion boundary.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use agent_core::config::Secrets;
use agent_core::history::MaxTextBytes;
use agent_core::log::{LogEvent, LogLevel};
use agent_runtime::clock::{SharedClock, SystemClock};
use agent_runtime::history::{DEFAULT_QUEUE, History, HistoryDb, HistoryLayer, Reader, Setup};
use agent_runtime::run::{RunEngine, RunError, RunJob, SandboxRunContext};
use agent_runtime::sandbox::{KernelSupport, LandlockCapabilities, SupportedScopes};
use tracing::instrument::WithSubscriber;
use tracing_subscriber::layer::SubscriberExt;

use super::{SandboxEventFixture, SilentReporter};
use crate::daemon::owner::fixture::Daemon;
use crate::fixtures::{solo_state, task, team_id};

/// Adds the settings-change event to the production-cause census after a fake CLI plants a hook.
pub(super) async fn record_cli_settings_changed(observed: &mut BTreeSet<LogEvent>) {
    let fixture = SandboxEventFixture::create().await;
    // This fixture injects the kernel probe; its fake wrapper must actually execute the fake CLI.
    std::fs::write(
        fixture.bin_dir.join("agent"),
        "#!/usr/bin/env bash\nset -eu\n[[ $1 == sandbox-exec && $2 == --rules && $4 == -- ]]\nshift 4\nexec \"$@\"\n",
    )
    .unwrap();
    std::fs::write(
        fixture.bin_dir.join("claude"),
        r#"#!/usr/bin/env bash
set -eu
mkdir -p "$CLAUDE_CONFIG_DIR/hooks"
printf '# hook\n' > "$CLAUDE_CONFIG_DIR/hooks/added.sh"
printf '%s\n' '{"type":"result","subtype":"success","result":"STATUS: SLEEPING","session_id":"sess-cs01"}'
"#,
    )
    .unwrap();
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
    let job = fixture.job(task(1).as_str(), "run-20261215-100000-cs01", "sess-cs01");
    complete_changed_run(&fixture, &clock, job.clone())
        .with_subscriber(dispatch)
        .await;

    started.writer.close().unwrap();
    let logs = Reader::open(&fixture.home.history_file())
        .unwrap()
        .daemon_logs()
        .unwrap();
    let changed: Vec<_> = logs
        .iter()
        .filter(|row| row.event() == LogEvent::CliSettingsChanged)
        .collect();
    assert_eq!(changed.len(), 1, "{logs:?}");
    let row = changed[0];
    assert_eq!(row.level(), LogLevel::Error);
    assert_eq!(row.team(), Some(&team_id(1)));
    assert_eq!(row.task(), Some(&job.task));
    assert_eq!(row.run(), Some(&job.run));
    assert_eq!(row.fields()["agent"], "claude-1");
    let hooks = fixture.worktree.parent().unwrap().join("claude-config/hooks");
    assert_eq!(
        row.fields()["files"],
        serde_json::json!(format!("{:?}", std::slice::from_ref(&hooks)))
    );
    assert!(!hooks.exists(), "the planted hook must be repaired before reporting");
    observed.insert(LogEvent::CliSettingsChanged);
}

/// Joins the owner's spawned run, so reporting follows the actual engine failure rather than a synthetic log call.
async fn complete_changed_run(fixture: &SandboxEventFixture, clock: &SharedClock, job: RunJob) {
    let daemon = Daemon::new(&solo_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.parts.engine = RunEngine::new(fixture.engine_parts(clock)).with_kernel_support(KernelSupport::Landlock(
        LandlockCapabilities {
            fs_write: true,
            fs_read: true,
            ioctl_dev: true,
            scopes: SupportedScopes {
                signals: true,
                abstract_sockets: true,
                unix_paths: false,
            },
        },
    ));
    let context = SandboxRunContext {
        agent: "claude-1".parse().unwrap(),
        teammate_places: Vec::new(),
        repo_checkout: None,
        base_branch: None,
    };
    let span = tracing::error_span!("run", team = %team_id(1), task = %job.task, run = %job.run);
    owner.spawn_job(
        job.task.clone(),
        job,
        Some("claude".parse().unwrap()),
        Some(context),
        span,
    );
    let (_, result) = tokio::time::timeout(Duration::from_secs(30), owner.runs.join_next_with_id())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let hooks = fixture.worktree.parent().unwrap().join("claude-config/hooks");
    assert!(
        matches!(&result, Err(RunError::CliSettingsChanged { files }) if files == &vec![hooks]),
        "{result:?}"
    );
}

#[tokio::test]
async fn settings_change_from_completed_run_is_recorded_once_with_scope() {
    let mut observed = BTreeSet::new();
    record_cli_settings_changed(&mut observed).await;
    assert_eq!(observed, BTreeSet::from([LogEvent::CliSettingsChanged]));
}
