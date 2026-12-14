//! A baseline task continues after startup migrates its daemon-authored records.

use agent_core::log::LogEvent;
use agent_core::status::TaskStatus;
use agent_runtime::history::Reader;
use agent_runtime::store::StateStore;

use super::fixture::Daemon;
use crate::fixtures::{solo_state, task};

#[tokio::test]
async fn records_startup_migrates_a_baseline_task_before_continuing_it() {
    let mut daemon = Daemon::new(&solo_state(), None);
    daemon.scenario(1, "done");
    let legacy = daemon.home.task_dir(&task(1));
    std::fs::create_dir_all(&legacy).unwrap();
    let gate = include_str!("../../../../agent-runtime/tests/fixtures/records-before-move/gate.json");
    std::fs::write(legacy.join("gate.json"), gate).unwrap();
    std::fs::write(legacy.join("checks.json"), "{}").unwrap();
    std::fs::write(legacy.join("review-pr7-pass2.md"), "baseline report — żółć").unwrap();
    daemon.start().await;
    let state = daemon.status_is(1, TaskStatus::Done).await;
    daemon.stop().await.unwrap();
    assert_eq!(state.find_task(&task(1)).unwrap().member.runs().len(), 1);
    let store = StateStore::open(daemon.home.clone()).await.unwrap();
    assert_eq!(
        store.load_gate_record(&task(1)).await.unwrap(),
        Some(serde_json::from_str(gate).unwrap())
    );
    for name in ["gate.json", "checks.json", "review-pr7-pass2.md"] {
        assert!(!legacy.join(name).exists(), "{name}");
        assert!(daemon.home.records_dir(&task(1)).join(name).is_file(), "{name}");
    }
    let logs = Reader::open(&daemon.home.history_file())
        .unwrap()
        .daemon_logs()
        .unwrap();
    let moved: Vec<_> = logs
        .iter()
        .filter(|log| log.event() == LogEvent::RecordsMoved)
        .collect();
    assert_eq!(moved.len(), 1);
    assert_eq!(moved[0].task(), Some(&task(1)));
    let files = moved[0].fields().get("files").unwrap().as_str().unwrap();
    for name in ["gate.json", "checks.json", "review-pr7-pass2.md"] {
        assert!(files.contains(name), "{files}");
    }
    drop(store);
    daemon.start().await;
    daemon.stop().await.unwrap();
    let logs = Reader::open(&daemon.home.history_file())
        .unwrap()
        .daemon_logs()
        .unwrap();
    assert_eq!(
        logs.iter().filter(|log| log.event() == LogEvent::RecordsMoved).count(),
        1
    );
}

#[tokio::test]
async fn records_context_is_written_outside_a_new_runs_writable_task_directory() {
    let mut daemon = Daemon::new(&solo_state(), None);
    let worktree = daemon.scenario(1, "big-context");
    std::fs::write(worktree.join(".fake-continue"), "").unwrap();
    daemon.start().await;
    daemon.status_is(1, TaskStatus::Done).await;
    daemon.stop().await.unwrap();
    let context = agent_runtime::run::context::read_context(&daemon.home.records_dir(&task(1)))
        .await
        .unwrap();
    assert_eq!(context.map(|record| record.context), Some(130_000));
    assert!(!daemon.home.task_dir(&task(1)).join("context.json").exists());
}

#[tokio::test]
async fn records_launch_refreshes_only_the_advisory_worker_ledger_copy() {
    let mut daemon = Daemon::new(&solo_state(), None);
    daemon.scenario(1, "done");
    let protected = daemon.home.records_dir(&task(1)).join("worker-steps.json");
    let copy = daemon.home.task_dir(&task(1)).join("worker-steps.json");
    std::fs::create_dir_all(protected.parent().unwrap()).unwrap();
    std::fs::create_dir_all(copy.parent().unwrap()).unwrap();
    let record = serde_json::to_string(&agent_core::decide::worker_steps::WorkerSteps::default()).unwrap();
    std::fs::write(&protected, &record).unwrap();
    std::fs::write(&copy, "forged copy").unwrap();
    daemon.start().await;
    daemon.status_is(1, TaskStatus::Done).await;
    daemon.stop().await.unwrap();
    assert!(copy.is_file(), "the run receives an advisory ledger copy");
    assert_eq!(std::fs::read_to_string(&copy).unwrap(), record);
    assert_eq!(std::fs::read_to_string(&protected).unwrap(), record);
}

/// Supplies the persisted startup migration cause to the exhaustive event test.
pub(super) async fn record_records_moved(observed: &mut std::collections::BTreeSet<LogEvent>) {
    let mut daemon = Daemon::new(&solo_state(), None);
    let legacy = daemon.home.task_dir(&task(1));
    std::fs::create_dir_all(&legacy).unwrap();
    std::fs::write(legacy.join("checks.json"), "{}").unwrap();
    daemon.start().await;
    daemon.stop().await.unwrap();
    let logs = Reader::open(&daemon.home.history_file())
        .unwrap()
        .daemon_logs()
        .unwrap();
    let moved = logs.iter().find(|row| row.event() == LogEvent::RecordsMoved).unwrap();
    assert_eq!(moved.level(), agent_core::log::LogLevel::Info);
    assert_eq!(moved.task(), Some(&task(1)));
    observed.insert(moved.event());
}

#[tokio::test]
async fn records_startup_moves_the_session_prompt_and_fix_pass_findings_of_a_baseline_task() {
    let mut daemon = Daemon::new(&solo_state(), None);
    daemon.scenario(1, "done");
    let legacy = daemon.home.task_dir(&task(1));
    std::fs::create_dir_all(&legacy).unwrap();
    std::fs::write(legacy.join("session-prompt.md"), "baseline session prompt").unwrap();
    std::fs::write(legacy.join("fix-pass-1-pr7-findings.md"), "baseline finding").unwrap();
    std::fs::write(legacy.join("description.md"), "run input").unwrap();
    daemon.start().await;
    let state = daemon.status_is(1, TaskStatus::Done).await;
    daemon.stop().await.unwrap();
    assert_eq!(state.find_task(&task(1)).unwrap().member.runs().len(), 1);
    let records = daemon.home.records_dir(&task(1));
    assert!(!legacy.join("fix-pass-1-pr7-findings.md").exists());
    assert!(records.join("fix-pass-1-pr7-findings.md").is_file());
    // The run start lays down the copy the run reads: it matches the protected record.
    assert_eq!(
        std::fs::read_to_string(legacy.join("session-prompt.md")).unwrap(),
        std::fs::read_to_string(records.join("session-prompt.md")).unwrap()
    );
    assert_eq!(
        std::fs::read_to_string(records.join("description.md")).unwrap(),
        "run input",
        "the run's description is taken over when the run ends"
    );
    let logs = Reader::open(&daemon.home.history_file())
        .unwrap()
        .daemon_logs()
        .unwrap();
    let moved: Vec<_> = logs
        .iter()
        .filter(|log| log.event() == LogEvent::RecordsMoved)
        .collect();
    assert_eq!(moved.len(), 1);
    let files = moved[0].fields().get("files").unwrap().as_str().unwrap();
    for name in ["session-prompt.md", "fix-pass-1-pr7-findings.md"] {
        assert!(files.contains(name), "{files}");
    }
}

#[tokio::test]
async fn records_launch_lays_the_session_prompt_copy_down_again_over_a_forged_one() {
    let mut daemon = Daemon::new(&solo_state(), None);
    daemon.scenario(1, "done");
    let copy = daemon.home.task_dir(&task(1)).join("session-prompt.md");
    std::fs::create_dir_all(copy.parent().unwrap()).unwrap();
    std::fs::write(&copy, "forged prompt").unwrap();
    daemon.start().await;
    daemon.status_is(1, TaskStatus::Done).await;
    daemon.stop().await.unwrap();
    let protected = daemon.home.session_prompt_file(&task(1));
    let record = std::fs::read_to_string(&protected).unwrap();
    assert_ne!(record, "forged prompt");
    assert_eq!(std::fs::read_to_string(&copy).unwrap(), record);
}

#[tokio::test]
async fn records_run_end_takes_the_description_and_findings_into_records() {
    let mut daemon = Daemon::new(&solo_state(), None);
    daemon.scenario(1, "done");
    let legacy = daemon.home.task_dir(&task(1));
    std::fs::create_dir_all(&legacy).unwrap();
    std::fs::write(legacy.join("description.md"), "run text — żółć").unwrap();
    daemon.start().await;
    daemon.status_is(1, TaskStatus::Done).await;
    daemon.stop().await.unwrap();
    let taken = daemon.home.records_dir(&task(1)).join("description.md");
    assert_eq!(std::fs::read_to_string(&taken).unwrap(), "run text — żółć");
}

#[tokio::test]
async fn records_run_end_takes_a_description_the_run_wrote_during_its_run() {
    let mut daemon = Daemon::new(&solo_state(), None);
    let legacy = daemon.home.task_dir(&task(1));
    std::fs::create_dir_all(&legacy).unwrap();
    daemon.scenario(1, &format!("write-description {}", legacy.display()));
    daemon.start().await;
    daemon.status_is(1, TaskStatus::Done).await;
    daemon.stop().await.unwrap();
    let taken = daemon.home.records_dir(&task(1)).join("description.md");
    assert_eq!(
        std::fs::read_to_string(&taken).unwrap(),
        "run text written during the run\n"
    );
}

#[tokio::test]
async fn records_a_run_that_rewrites_its_copies_changes_no_record_and_no_decision() {
    let mut daemon = Daemon::new(&solo_state(), None);
    let legacy = daemon.home.task_dir(&task(1));
    std::fs::create_dir_all(&legacy).unwrap();
    let records = daemon.home.records_dir(&task(1));
    std::fs::create_dir_all(&records).unwrap();
    std::fs::write(records.join("fix-pass-1-pr7-findings.md"), "daemon finding").unwrap();
    daemon.scenario(1, &format!("rewrite-task-files {}", legacy.display()));
    daemon.start().await;
    let state = daemon.status_is(1, TaskStatus::Done).await;
    daemon.stop().await.unwrap();
    assert_eq!(state.find_task(&task(1)).unwrap().member.runs().len(), 1);
    assert_eq!(
        std::fs::read_to_string(legacy.join("fix-pass-1-pr7-findings.md")).unwrap(),
        "forged by the run\n",
        "the run rewrote its copy"
    );
    assert_eq!(
        std::fs::read_to_string(records.join("fix-pass-1-pr7-findings.md")).unwrap(),
        "daemon finding"
    );
    let session = std::fs::read_to_string(records.join("session-prompt.md")).unwrap();
    assert!(!session.contains("forged by the run"), "{session}");
}

#[tokio::test]
async fn records_an_unreadable_run_input_does_not_stop_the_daemon() {
    let mut daemon = Daemon::new(&solo_state(), None);
    daemon.scenario(1, "done");
    let legacy = daemon.home.task_dir(&task(1));
    std::fs::create_dir_all(&legacy).unwrap();
    std::fs::write(legacy.join("description.md"), [0xff_u8, 0xfe]).unwrap();
    daemon.start().await;
    let state = daemon.status_is(1, TaskStatus::Done).await;
    daemon
        .stop()
        .await
        .expect("a refused run input is not a failure of the daemon");
    assert_eq!(state.find_task(&task(1)).unwrap().member.runs().len(), 1);
    assert!(!daemon.home.records_dir(&task(1)).join("description.md").exists());
}
