//! Trusted task records are kept outside the run's writable task directory.

use std::num::NonZeroU32;
use std::path::PathBuf;

use agent_core::config::AbsolutePath;
use agent_core::ids::TaskId;
use agent_core::state::PrNumber;
use agent_runtime::store::Home;

#[test]
fn records_paths_are_outside_the_writable_task_directory() {
    let home = Home::new(&"/srv/agents".parse::<AbsolutePath>().unwrap());
    let task: TaskId = "task-20261111-153601-k3x9".parse().unwrap();
    let root = PathBuf::from("/srv/agents/records/task-20261111-153601-k3x9");
    let pr = PrNumber::new(NonZeroU32::new(7).unwrap());
    for (actual, expected) in [
        (home.records_dir(&task), root.clone()),
        (home.gate_record_file(&task), root.join("gate.json")),
        (home.checks_file(&task), root.join("checks.json")),
        (home.review_report_file(&task, pr, 2), root.join("review-pr7-pass2.md")),
    ] {
        assert_eq!(actual, expected);
        assert!(!actual.starts_with(home.task_dir(&task)));
    }
}

#[tokio::test]
async fn records_writes_keep_current_previous_checks_and_reports_protected() {
    use agent_core::state::{ChecksRecord, GateRecord};
    use agent_runtime::store::StateStore;
    let dir = tempfile::tempdir().unwrap();
    let home = Home::new(&dir.path().to_str().unwrap().parse().unwrap());
    let store = StateStore::open(home.clone()).await.unwrap();
    let task: TaskId = "task-20261111-153601-k3x9".parse().unwrap();
    let record: GateRecord = serde_json::from_str(include_str!("fixtures/records-before-move/gate.json")).unwrap();
    store.save_gate_record(&task, &record).await.unwrap();
    store.save_gate_record(&task, &record).await.unwrap();
    assert_eq!(store.load_gate_record(&task).await.unwrap(), Some(record.clone()));
    store.save_checks_record(&task, &ChecksRecord::default()).await.unwrap();
    let pr = PrNumber::new(NonZeroU32::new(7).unwrap());
    store.save_review_report(&task, pr, 2, "żółć").await.unwrap();
    assert_eq!(store.load_gate_record(&task).await.unwrap(), Some(record.clone()));
    assert_eq!(store.previous_gate_record(&task).await.unwrap(), Some(record));
    assert_eq!(
        store.load_checks_record(&task).await.unwrap(),
        Some(ChecksRecord::default())
    );
    assert_eq!(
        store.load_review_report(&task, pr, 2).await.unwrap(),
        Some("żółć".into())
    );
    for name in ["gate.json", "gate-previous.json", "checks.json", "review-pr7-pass2.md"] {
        assert!(home.records_dir(&task).join(name).is_file());
        assert!(!home.task_dir(&task).join(name).exists());
    }
}

#[tokio::test]
async fn records_migration_preserves_baseline_files_and_newer_records_only_once() {
    use agent_core::state::GateRecord;
    use agent_runtime::store::StateStore;
    let dir = tempfile::tempdir().unwrap();
    let home = Home::new(&dir.path().to_str().unwrap().parse().unwrap());
    let task: TaskId = "task-20261111-153601-k3x9".parse().unwrap();
    let source = home.task_dir(&task);
    std::fs::create_dir_all(&source).unwrap();
    let gate = include_str!("fixtures/records-before-move/gate.json");
    for (name, body) in [
        ("gate.json", gate),
        ("gate-previous.json", gate),
        ("checks.json", "{}"),
        ("review-pr7-pass2.md", "żółć"),
        ("context.json", "{}"),
        ("worker-step-claims.json", "{}"),
        ("worker-steps.json", "{}"),
        ("worker-step-refusals.json", "{}"),
        ("worker-step-returns.json", "{}"),
        ("worker-step-notices.json", "{}"),
        ("worker-recovery-1.json", "{}"),
        ("findings-shown.json", "{}"),
    ] {
        std::fs::write(source.join(name), body).unwrap();
    }
    std::fs::write(source.join("description.md"), "run input").unwrap();
    std::fs::create_dir_all(home.records_dir(&task)).unwrap();
    std::fs::write(home.records_dir(&task).join("context.json"), "newer").unwrap();
    let store = StateStore::open(home.clone()).await.unwrap();
    store.migrate_records().await.unwrap();
    assert_eq!(
        store.load_gate_record(&task).await.unwrap(),
        Some(serde_json::from_str::<GateRecord>(gate).unwrap())
    );
    assert_eq!(
        store.previous_gate_record(&task).await.unwrap(),
        store.load_gate_record(&task).await.unwrap()
    );
    for name in [
        "gate.json",
        "gate-previous.json",
        "checks.json",
        "review-pr7-pass2.md",
        "worker-step-claims.json",
        "worker-steps.json",
        "worker-step-refusals.json",
        "worker-step-returns.json",
        "worker-step-notices.json",
        "worker-recovery-1.json",
        "findings-shown.json",
    ] {
        assert!(home.records_dir(&task).join(name).is_file(), "{name}");
        assert!(!source.join(name).exists(), "{name}");
    }
    assert_eq!(
        std::fs::read_to_string(home.records_dir(&task).join("context.json")).unwrap(),
        "newer"
    );
    assert_eq!(std::fs::read_to_string(source.join("context.json.old")).unwrap(), "{}");
    assert_eq!(
        std::fs::read_to_string(source.join("description.md")).unwrap(),
        "run input"
    );
    std::fs::write(source.join("gate.json"), "forged after upgrade").unwrap();
    drop(store);
    let store = StateStore::open(home.clone()).await.unwrap();
    store.migrate_records().await.unwrap();
    assert_eq!(
        store.load_gate_record(&task).await.unwrap(),
        Some(serde_json::from_str::<GateRecord>(gate).unwrap())
    );
    assert_eq!(
        std::fs::read_to_string(source.join("gate.json")).unwrap(),
        "forged after upgrade"
    );
}

#[tokio::test]
async fn records_migration_rejects_links_instead_of_trusting_writable_targets() {
    use agent_runtime::store::{StateStore, StoreError};
    for link_directory in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(&dir.path().to_str().unwrap().parse().unwrap());
        let store = StateStore::open(home.clone()).await.unwrap();
        let task: TaskId = "task-20261111-153601-k3x9".parse().unwrap();
        let writable = home.root().join("writable");
        std::fs::create_dir(&writable).unwrap();
        std::fs::write(writable.join("gate.json"), "{}").unwrap();
        let path = if link_directory {
            let path = home.task_dir(&task);
            std::os::unix::fs::symlink(&writable, &path).unwrap();
            path
        } else {
            std::fs::create_dir_all(home.task_dir(&task)).unwrap();
            let path = home.gate_record_file(&task);
            let legacy = home.task_dir(&task).join("gate.json");
            std::os::unix::fs::symlink(writable.join("gate.json"), &legacy).unwrap();
            assert!(!path.exists());
            legacy
        };
        let result = store.migrate_records().await;
        assert!(matches!(result, Err(StoreError::RecordType { path: rejected }) if rejected == path));
        assert!(!home.gate_record_file(&task).exists());
    }
}

#[tokio::test]
async fn records_gate_copy_is_advisory_and_cannot_replace_the_protected_record() {
    use agent_core::state::GateRecord;
    use agent_runtime::store::StateStore;
    let dir = tempfile::tempdir().unwrap();
    let home = Home::new(&dir.path().to_str().unwrap().parse().unwrap());
    let store = StateStore::open(home.clone()).await.unwrap();
    let task: TaskId = "task-20261111-153601-k3x9".parse().unwrap();
    let record: GateRecord = serde_json::from_str(include_str!("fixtures/records-before-move/gate.json")).unwrap();
    store.save_gate_record(&task, &record).await.unwrap();
    store.save_gate_record_copy(&task, &record).await.unwrap();
    let copy = home.task_dir(&task).join("gate.json");
    assert!(copy.is_file());
    assert_eq!(
        serde_json::from_slice::<GateRecord>(&std::fs::read(&copy).unwrap()).unwrap(),
        record
    );
    std::fs::write(&copy, "forged").unwrap();
    assert_eq!(store.load_gate_record(&task).await.unwrap(), Some(record.clone()));
    store.save_gate_record_copy(&task, &record).await.unwrap();
    assert_eq!(
        serde_json::from_slice::<GateRecord>(&std::fs::read(&copy).unwrap()).unwrap(),
        record
    );
}

#[tokio::test]
async fn records_migration_rejects_hard_linked_records() {
    use agent_runtime::store::{StateStore, StoreError};
    let dir = tempfile::tempdir().unwrap();
    let home = Home::new(&dir.path().to_str().unwrap().parse().unwrap());
    let store = StateStore::open(home.clone()).await.unwrap();
    let task: TaskId = "task-20261111-153601-k3x9".parse().unwrap();
    let writable = home.root().join("writable");
    std::fs::create_dir(&writable).unwrap();
    std::fs::write(writable.join("gate.json"), "{}").unwrap();
    std::fs::create_dir_all(home.task_dir(&task)).unwrap();
    let legacy = home.task_dir(&task).join("gate.json");
    std::fs::hard_link(writable.join("gate.json"), &legacy).unwrap();

    let result = store.migrate_records().await;

    assert!(matches!(result, Err(StoreError::RecordType { path: rejected }) if rejected == legacy));
    assert!(!home.gate_record_file(&task).exists());
}

#[tokio::test]
async fn records_migration_creates_no_directory_for_a_task_without_records() {
    let dir = tempfile::tempdir().unwrap();
    let home = Home::new(&dir.path().to_str().unwrap().parse().unwrap());
    let store = agent_runtime::store::StateStore::open(home.clone()).await.unwrap();
    let task: TaskId = "task-20261111-153601-k3x9".parse().unwrap();
    std::fs::create_dir_all(home.task_dir(&task)).unwrap();
    std::fs::write(home.task_dir(&task).join("run-input.md"), "not a record").unwrap();

    store.migrate_records().await.unwrap();

    assert!(!home.records_dir(&task).exists());
}

#[test]
fn records_session_and_fix_pass_paths_are_protected_with_task_copies() {
    let home = Home::new(&"/srv/agents".parse::<AbsolutePath>().unwrap());
    let task: TaskId = "task-20261111-153601-k3x9".parse().unwrap();
    let root = PathBuf::from("/srv/agents/records/task-20261111-153601-k3x9");
    let pr = PrNumber::new(NonZeroU32::new(7).unwrap());
    for (actual, expected) in [
        (home.session_prompt_file(&task), root.join("session-prompt.md")),
        (
            home.session_prompt_copy_file(&task),
            home.task_dir(&task).join("session-prompt.md"),
        ),
        (
            home.fix_pass_findings_file_of(&task, pr, 2),
            root.join("fix-pass-2-pr7-findings.md"),
        ),
        (
            home.fix_pass_findings_copy_of(&task, pr, 2),
            home.task_dir(&task).join("fix-pass-2-pr7-findings.md"),
        ),
    ] {
        assert_eq!(actual, expected);
    }
}

#[tokio::test]
async fn records_migration_moves_session_prompt_and_fix_pass_findings_once() {
    use agent_runtime::store::StateStore;
    let dir = tempfile::tempdir().unwrap();
    let home = Home::new(&dir.path().to_str().unwrap().parse().unwrap());
    let task: TaskId = "task-20261111-153601-k3x9".parse().unwrap();
    let source = home.task_dir(&task);
    std::fs::create_dir_all(&source).unwrap();
    let daemon_files = [
        "session-prompt.md",
        "fix-pass-2-pr7-findings.md",
        "fix-pass-1-findings.md",
    ];
    for name in daemon_files {
        std::fs::write(source.join(name), "daemon text").unwrap();
    }
    std::fs::write(source.join("description.md"), "run input").unwrap();
    let store = StateStore::open(home.clone()).await.unwrap();
    store.migrate_records().await.unwrap();
    for name in daemon_files {
        assert_eq!(
            std::fs::read_to_string(home.records_dir(&task).join(name)).unwrap(),
            "daemon text",
            "{name}"
        );
        assert!(!source.join(name).exists(), "{name}");
    }
    assert_eq!(
        std::fs::read_to_string(source.join("description.md")).unwrap(),
        "run input"
    );
    std::fs::write(source.join("session-prompt.md"), "written by a run after the upgrade").unwrap();
    drop(store);
    let store = StateStore::open(home.clone()).await.unwrap();
    store.migrate_records().await.unwrap();
    assert_eq!(
        std::fs::read_to_string(home.records_dir(&task).join("session-prompt.md")).unwrap(),
        "daemon text"
    );
    assert_eq!(
        std::fs::read_to_string(source.join("session-prompt.md")).unwrap(),
        "written by a run after the upgrade"
    );
}

#[tokio::test]
async fn records_intake_copies_run_inputs_and_later_writes_do_not_reach_the_copy() {
    use agent_runtime::store::StateStore;
    let dir = tempfile::tempdir().unwrap();
    let home = Home::new(&dir.path().to_str().unwrap().parse().unwrap());
    let task: TaskId = "task-20261111-153601-k3x9".parse().unwrap();
    let source = home.task_dir(&task);
    std::fs::create_dir_all(&source).unwrap();
    std::fs::write(source.join("description-2.1.md"), "first description").unwrap();
    let store = StateStore::open(home.clone()).await.unwrap();
    store.intake_run_inputs(&task).await.unwrap();
    let records = home.records_dir(&task);
    assert_eq!(
        std::fs::read_to_string(records.join("description-2.1.md")).unwrap(),
        "first description"
    );
    std::fs::write(source.join("description-2.1.md"), "written after the run").unwrap();
    store.intake_run_inputs(&task).await.unwrap();
    assert_eq!(
        std::fs::read_to_string(records.join("description-2.1.md")).unwrap(),
        "written after the run"
    );
}

#[tokio::test]
async fn records_intake_refuses_an_unreadable_input_and_takes_the_rest() {
    use agent_runtime::store::StateStore;
    let dir = tempfile::tempdir().unwrap();
    let home = Home::new(&dir.path().to_str().unwrap().parse().unwrap());
    let task: TaskId = "task-20261111-153601-k3x9".parse().unwrap();
    let source = home.task_dir(&task);
    let records = home.records_dir(&task);
    std::fs::create_dir_all(&source).unwrap();
    std::fs::create_dir_all(&records).unwrap();
    std::fs::write(source.join("description.md"), "readable run text").unwrap();
    std::fs::write(source.join("description-bin.md"), [0xff_u8, 0xfe]).unwrap();
    // One byte over the 1 MiB bound of a run input.
    let too_large = vec![b'a'; (1 << 20) + 1];
    std::fs::write(source.join("description-big.md"), too_large).unwrap();
    std::fs::create_dir(source.join("description-dir.md")).unwrap();
    std::fs::write(records.join("description-big.md"), "old copy").unwrap();
    let store = StateStore::open(home.clone()).await.unwrap();
    store.intake_run_inputs(&task).await.unwrap();
    assert_eq!(
        std::fs::read_to_string(records.join("description.md")).unwrap(),
        "readable run text"
    );
    for name in ["description-bin.md", "description-big.md", "description-dir.md"] {
        assert!(!records.join(name).exists(), "{name} is refused, so it has no copy");
    }
}

#[tokio::test]
async fn records_intake_refuses_a_fifo_input_without_waiting_for_a_writer() {
    use agent_runtime::store::StateStore;
    let dir = tempfile::tempdir().unwrap();
    let home = Home::new(&dir.path().to_str().unwrap().parse().unwrap());
    let task: TaskId = "task-20261111-153602-k3x9".parse().unwrap();
    let source = home.task_dir(&task);
    let records = home.records_dir(&task);
    std::fs::create_dir_all(&source).unwrap();
    std::fs::create_dir_all(&records).unwrap();
    // A run can make a FIFO in its task directory; a read of it would wait for a writer that never comes.
    let made = std::process::Command::new("mkfifo")
        .arg(source.join("description.md"))
        .status()
        .unwrap();
    assert!(made.success(), "mkfifo: {made}");
    let store = StateStore::open(home.clone()).await.unwrap();
    let outcome = tokio::time::timeout(std::time::Duration::from_secs(3), store.intake_run_inputs(&task))
        .await
        .expect("the intake of a FIFO input returned");
    outcome.unwrap();
    assert!(!records.join("description.md").exists(), "a refused FIFO has no copy");
}

#[tokio::test]
async fn records_intake_refuses_a_symlink_input_and_keeps_no_copy() {
    use agent_runtime::store::StateStore;
    let dir = tempfile::tempdir().unwrap();
    let home = Home::new(&dir.path().to_str().unwrap().parse().unwrap());
    let task: TaskId = "task-20261111-153603-k3x9".parse().unwrap();
    let source = home.task_dir(&task);
    let records = home.records_dir(&task);
    std::fs::create_dir_all(&source).unwrap();
    std::fs::create_dir_all(&records).unwrap();
    // A run points its description at a file outside its task directory: the daemon must not read that file into
    // the records, the PR description is built from them.
    let outside = dir.path().join("outside.txt");
    std::fs::write(&outside, "text outside the task directory").unwrap();
    std::os::unix::fs::symlink(&outside, source.join("description.md")).unwrap();
    let store = StateStore::open(home.clone()).await.unwrap();
    store.intake_run_inputs(&task).await.unwrap();
    assert!(
        !records.join("description.md").exists(),
        "a symlinked input is refused, so it has no copy"
    );
    assert_eq!(
        std::fs::read_to_string(&outside).unwrap(),
        "text outside the task directory"
    );
}

#[tokio::test]
async fn records_intake_reports_a_copy_that_cannot_be_removed() {
    use agent_runtime::store::{StateStore, StoreError};
    let dir = tempfile::tempdir().unwrap();
    let home = Home::new(&dir.path().to_str().unwrap().parse().unwrap());
    let task: TaskId = "task-20261111-153601-k3x9".parse().unwrap();
    std::fs::create_dir_all(home.task_dir(&task)).unwrap();
    let stale = home.records_dir(&task).join("description-gone.md");
    std::fs::create_dir_all(&stale).unwrap();
    let store = StateStore::open(home.clone()).await.unwrap();
    let error = store
        .intake_run_inputs(&task)
        .await
        .expect_err("a directory is no copy");
    assert!(matches!(error, StoreError::RemoveCopy { path, .. } if path == stale));
}

#[tokio::test]
async fn records_startup_takes_run_inputs_of_every_baseline_task_once() {
    use agent_runtime::store::StateStore;
    let dir = tempfile::tempdir().unwrap();
    let home = Home::new(&dir.path().to_str().unwrap().parse().unwrap());
    let task: TaskId = "task-20261111-153601-k3x9".parse().unwrap();
    let source = home.task_dir(&task);
    std::fs::create_dir_all(&source).unwrap();
    std::fs::write(source.join("description.md"), "baseline text").unwrap();
    let store = StateStore::open(home.clone()).await.unwrap();
    store.migrate_records().await.unwrap();
    let records = home.records_dir(&task);
    assert_eq!(
        std::fs::read_to_string(records.join("description.md")).unwrap(),
        "baseline text",
        "the run's description of the baseline is taken at the first start"
    );
    std::fs::write(source.join("description.md"), "written after the upgrade").unwrap();
    store.migrate_records().await.unwrap();
    assert_eq!(
        std::fs::read_to_string(records.join("description.md")).unwrap(),
        "baseline text",
        "the startup intake runs once: a later start takes no input of a task"
    );
}

#[tokio::test]
async fn records_intake_does_not_take_review_findings() {
    use agent_runtime::store::StateStore;
    let dir = tempfile::tempdir().unwrap();
    let home = Home::new(&dir.path().to_str().unwrap().parse().unwrap());
    let task: TaskId = "task-20261111-153601-k3x9".parse().unwrap();
    let source = home.task_dir(&task);
    std::fs::create_dir_all(&source).unwrap();
    std::fs::write(source.join("review-pr7-pass2-findings.md"), "findings").unwrap();
    let store = StateStore::open(home.clone()).await.unwrap();
    store.intake_run_inputs(&task).await.unwrap();
    assert!(
        !home.records_dir(&task).join("review-pr7-pass2-findings.md").exists(),
        "the checkpoint reads the live findings, so no copy of them is kept"
    );
}

#[tokio::test]
async fn records_intake_keeps_an_unchanged_copy() {
    use agent_runtime::store::StateStore;
    use std::os::unix::fs::MetadataExt;
    let dir = tempfile::tempdir().unwrap();
    let home = Home::new(&dir.path().to_str().unwrap().parse().unwrap());
    let task: TaskId = "task-20261111-153601-k3x9".parse().unwrap();
    let source = home.task_dir(&task);
    std::fs::create_dir_all(&source).unwrap();
    std::fs::write(source.join("description.md"), "unchanged text").unwrap();
    let store = StateStore::open(home.clone()).await.unwrap();
    store.intake_run_inputs(&task).await.unwrap();
    let copy = home.records_dir(&task).join("description.md");
    let first = std::fs::metadata(&copy).unwrap().ino();
    store.intake_run_inputs(&task).await.unwrap();
    assert_eq!(
        std::fs::metadata(&copy).unwrap().ino(),
        first,
        "an unchanged input is not copied again"
    );
    assert_eq!(std::fs::read_to_string(&copy).unwrap(), "unchanged text");
}

#[tokio::test]
async fn acceptance_question_without_refusal_loads_and_saves_byte_for_byte() {
    use agent_runtime::store::StateStore;
    let dir = tempfile::tempdir().unwrap();
    let home = Home::new(&dir.path().to_str().unwrap().parse().unwrap());
    let store = StateStore::open(home.clone()).await.unwrap();
    let task: TaskId = "task-20261111-153601-k3x9".parse().unwrap();
    let path = home.acceptance_question_file(&task);
    let before = include_str!("fixtures/acceptance-question-before-refusal.json");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, before).unwrap();
    let loaded = store
        .load_acceptance_question(&task)
        .await
        .unwrap()
        .expect("the sidecar loads");
    assert_eq!(loaded.refusal, None);
    store.save_acceptance_question(&task, &loaded).await.unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
}
