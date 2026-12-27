//! `[repo.stages] after_pr_merged` checks run through the gate service on the merge commit after the harness merges
//! a pull request; a failed check tells the human and changes nothing.

use std::collections::BTreeSet;

use agent_core::config::StageName;
use agent_core::ids::{TaskId, TeamId};
use agent_core::log::{LogEvent, LogLevel};
use agent_core::state::{Completion, ItemPhase, MergeMode, RoundEnd, StageCheckOutcome, StageCheckRecord};
use agent_runtime::history::Reader;
use serde_json::json;

use super::Pulls;
use super::rig::{ONE, PARALLEL, Rig, investigator, normal};
use crate::daemon::owner::Owner;
use crate::daemon::owner::fixture::{Daemon, LogEvents};
use agent_core::config::AbsolutePath;
use agent_core::state::PrNumber;
use agent_core::state::StageCheckResult;
use agent_core::state::State;
use std::fmt::Write as _;
use std::num::NonZeroU32;
use std::str::FromStr;
use std::sync::Arc;
use tracing_subscriber::layer::SubscriberExt;

use agent_core::protocol::{AnswerInput, AnswerList, AnswerRequest, Client, Command, Reply, StatusRequest};
use agent_core::questions::Verdict;
use agent_core::status::TaskStatus;

use super::rig::open_store;
use crate::client::Connection;
use crate::daemon::gate::{GateQueue, RunAgain};
use crate::daemon::owner::{MAX_RUNS, OwnerParts};
use agent_core::state::AfterMergeQuestionState;
use agent_runtime::agentbus::AgentBus;
use agent_runtime::autopilot_prompts::AutopilotPrompts;
use agent_runtime::checks_prompts::ChecksPrompts;
use agent_runtime::harness_prompts::HarnessPrompts;
use agent_runtime::history::Writer;
use agent_runtime::process::Supervisor;
use agent_runtime::prompts::PromptLoader;
use agent_runtime::questions_prompts::QuestionsPrompts;
use agent_runtime::run::{EngineParts, RunEngine, RunTimings};
use agent_runtime::settings::Settings;
use agent_runtime::team_prompts::TeamPrompts;
use rand::{SeedableRng, rngs::StdRng};
use tokio::sync::{broadcast, mpsc};
use tokio_util::sync::CancellationToken;

/// A rules file with one `after_pr_merged` check `name` that runs `script`.
fn after_merge_rules(name: &str, script: &str) -> String {
    let run = serde_json::to_string(script).unwrap();
    format!("[repo.stages]\nafter_pr_merged = [{{ name = {name:?}, run = [\"sh\", \"-c\", {run}] }}]\n")
}

/// A rig whose lead finishes one item and whose two reviewers approve it.
async fn autopilot_rig() -> Rig {
    let rig = Rig::new(
        &[
            normal("claude-1", "work"),
            investigator("inv-r1", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-r2", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        5,
        false,
    )
    .await;
    std::fs::write(rig.repo.join(".git/info/exclude"), ".fake-*\n").unwrap();
    rig
}

/// Waits until `task` has at least `count` saved stage records and returns them.
async fn stage_records(rig: &Rig, task: &TaskId, count: usize) -> Vec<StageCheckRecord> {
    rig.wait_for(&format!("{count} stage record(s) of {task}"), || {
        std::fs::read(rig.home.stages_file(task))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Vec<StageCheckRecord>>(&bytes).ok())
            .is_some_and(|records| records.len() >= count)
    })
    .await;
    serde_json::from_slice(&std::fs::read(rig.home.stages_file(task)).unwrap()).unwrap()
}

#[tokio::test]
async fn a_check_after_the_merge_runs_on_the_merge_commit_and_its_pass_tells_nothing() {
    let mut rig = autopilot_rig().await;
    let head = rig.home.root().join("merge-head");
    let script = format!("git rev-parse HEAD > {}; exit 0", head.display());
    rig.write_rules(&after_merge_rules("head", &script));
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    rig.item_where("1.1", "merged", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    let merge_commit = rig.remote_tip("main");
    let records = stage_records(&rig, &lead, 1).await;
    rig.notification_with("is merged").await;
    rig.notification_with("is finished").await;
    rig.stop().await.unwrap();

    assert_eq!(records.len(), 1);
    assert_eq!(records[0].stage, StageName::AfterPrMerged);
    assert_eq!(records[0].check.as_str(), "head");
    assert_eq!(records[0].commit.as_str(), merge_commit);
    assert_eq!(records[0].outcome, StageCheckOutcome::Passed);
    assert_eq!(records[0].exit_code, Some(0));
    assert_eq!(std::fs::read_to_string(&head).unwrap().trim(), merge_commit);
    assert!(records[0].log.as_path().is_file());
    let notifications = rig.notifications();
    assert_eq!(
        notifications.iter().filter(|text| text.contains("is merged")).count(),
        1,
        "{notifications:?}"
    );
    assert!(
        notifications
            .iter()
            .all(|text| !text.contains("Check head") && !text.contains("Nothing was undone")),
        "{notifications:?}"
    );
}

#[tokio::test]
async fn a_stage_check_result_is_logged_once_with_its_fields() {
    let mut rig = autopilot_rig().await;
    let marker = rig.home.root().join("second-check-started");
    let slow = format!("touch {marker:?}; sleep 30");
    let rules = |second: &str| {
        let run = serde_json::to_string(second).unwrap();
        format!(
            "[repo.stages]\nafter_pr_merged = [\n    {{ name = \"pass-check\", run = [\"sh\", \"-c\", \"exit 0\"] }},\n    {{ name = \"fail-check\", run = [\"sh\", \"-c\", {run}] }},\n]\n"
        )
    };
    rig.write_rules(&rules(&slow));
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();
    rig.item_where("1.1", "merged", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    rig.wait_for("the second after-merge check to start", || marker.exists())
        .await;
    rig.stop().await.unwrap();
    let first = stage_records(&rig, &lead, 1).await;
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].check.as_str(), "pass-check");

    rig.write_rules(&rules("exit 3"));
    rig.start().await;
    let records = stage_records(&rig, &lead, 2).await;
    rig.stop().await.unwrap();
    assert_eq!(records.len(), 2);
    let failed_record = records
        .iter()
        .find(|record| record.check.as_str() == "fail-check")
        .expect("the failed check record");
    let commit = first[0].commit.as_str();

    let logs = Reader::open(&rig.home.history_file()).unwrap().daemon_logs().unwrap();
    let rows: Vec<_> = logs
        .iter()
        .filter(|row| row.event() == LogEvent::StageCheckFinished)
        .collect();
    assert_eq!(rows.len(), 2, "{rows:?}");
    let passed = rows
        .iter()
        .find(|row| row.fields().get("check").and_then(|value| value.as_str()) == Some("pass-check"))
        .expect("a row for the passed check");
    let failed = rows
        .iter()
        .find(|row| row.fields().get("check").and_then(|value| value.as_str()) == Some("fail-check"))
        .expect("a row for the failed check");
    for (row, check, outcome, log) in [
        (passed, "pass-check", "passed", &first[0].log),
        (failed, "fail-check", "failed", &failed_record.log),
    ] {
        let log_text = log.as_path().display().to_string();
        assert_eq!(row.team(), Some(&team));
        assert_eq!(row.task(), Some(&lead));
        assert_eq!(
            row.fields().get("stage").and_then(|value| value.as_str()),
            Some("after_pr_merged")
        );
        assert_eq!(row.fields().get("check").and_then(|value| value.as_str()), Some(check));
        assert_eq!(
            row.fields().get("commit").and_then(|value| value.as_str()),
            Some(commit)
        );
        assert_eq!(
            row.fields().get("outcome").and_then(|value| value.as_str()),
            Some(outcome)
        );
        assert_eq!(
            row.fields().get("log").and_then(|value| value.as_str()),
            Some(log_text.as_str())
        );
    }
    assert!(passed.fields().get("exit_code").is_none(), "{passed:?}");
    assert_eq!(failed.fields().get("exit_code"), Some(&json!(3)));
    assert_eq!(passed.level(), LogLevel::Info, "{passed:?}");
    assert_eq!(failed.level(), LogLevel::Warn, "{failed:?}");
}

#[tokio::test]
async fn a_passed_stage_check_is_emitted_at_info_and_dropped_at_the_warn_log_level() {
    let mut rig = autopilot_rig().await;
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    std::fs::write(rig.home.config_file(), format!("{config}\n[log]\nlevel = \"warn\"\n")).unwrap();
    rig.write_rules(&after_merge_rules("logged", "exit 0"));
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();
    rig.item_where("1.1", "merged", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    let records = stage_records(&rig, &lead, 1).await;
    rig.stop().await.unwrap();

    assert_eq!(records.len(), 1);
    assert_eq!(records[0].outcome, StageCheckOutcome::Passed);
    let logs = Reader::open(&rig.home.history_file()).unwrap().daemon_logs().unwrap();
    let rows: Vec<_> = logs
        .iter()
        .filter(|row| row.event() == LogEvent::StageCheckFinished)
        .collect();
    assert!(rows.is_empty(), "{rows:?}");
}

/// Runs a passing after-merge check and requires its persisted `stage_check_finished` row.
pub(super) async fn record_stage_check_finished(observed: &mut BTreeSet<LogEvent>) {
    let mut rig = autopilot_rig().await;
    rig.write_rules(&after_merge_rules("logged", "exit 0"));
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();
    rig.item_where("1.1", "merged", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    let records = stage_records(&rig, &lead, 1).await;
    rig.stop().await.unwrap();

    let logs = Reader::open(&rig.home.history_file()).unwrap().daemon_logs().unwrap();
    let row = logs
        .iter()
        .find(|entry| entry.event() == LogEvent::StageCheckFinished)
        .expect("a finished stage check must be recorded as stage_check_finished");
    assert_eq!(row.team(), Some(&team));
    assert_eq!(row.task(), Some(&lead));
    assert_eq!(
        row.fields().get("stage").and_then(|value| value.as_str()),
        Some("after_pr_merged")
    );
    assert_eq!(
        row.fields().get("check").and_then(|value| value.as_str()),
        Some("logged")
    );
    assert_eq!(
        row.fields().get("commit").and_then(|value| value.as_str()),
        Some(records[0].commit.as_str())
    );
    assert_eq!(
        row.fields().get("outcome").and_then(|value| value.as_str()),
        Some("passed")
    );
    let log_text = records[0].log.as_path().display().to_string();
    assert_eq!(
        row.fields().get("log").and_then(|value| value.as_str()),
        Some(log_text.as_str())
    );
    observed.insert(LogEvent::StageCheckFinished);
}

#[tokio::test]
async fn a_failed_check_after_the_merge_notifies_the_human_and_changes_nothing() {
    let mut rig = autopilot_rig().await;
    rig.write_rules(&after_merge_rules("publish-check", "exit 3"));
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    rig.item_where("1.1", "merged", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    let records = stage_records(&rig, &lead, 1).await;
    let notification = rig
        .notification_with("Check publish-check after the merge of pull request 1")
        .await;
    let state = rig.state();
    rig.stop().await.unwrap();

    assert_eq!(records.len(), 1);
    assert_eq!(records[0].stage, StageName::AfterPrMerged);
    assert_eq!(records[0].check.as_str(), "publish-check");
    assert_eq!(records[0].outcome, StageCheckOutcome::Failed);
    assert_eq!(records[0].exit_code, Some(3));
    assert!(notification.contains("publish-check"), "{notification}");
    assert!(notification.contains("failed"), "{notification}");
    assert!(notification.contains("Nothing was undone"), "{notification}");
    let notifications = rig.notifications();
    let failures: Vec<_> = notifications
        .iter()
        .filter(|text| text.contains("Check publish-check"))
        .collect();
    assert_eq!(failures.len(), 1, "{notifications:?}");

    let team_state = state.team(&team).expect("team in state");
    let item = team_state.item("1.1".parse().unwrap()).expect("item in team");
    assert!(
        matches!(
            item.phase(),
            ItemPhase::Done {
                completion: Completion::Merged { .. }
            }
        ),
        "item phase: {:?}",
        item.phase()
    );
    let round = team_state.rounds().last().expect("last round");
    assert_eq!(round.ended(), Some(RoundEnd::Merged));
}

/// An owner with the GitHub connection of the fixture and its notification channel.
async fn owner_with_pulls(
    state: &agent_core::state::State,
) -> (
    Daemon,
    Owner,
    tokio::sync::mpsc::Receiver<crate::daemon::notifier::Delivery>,
) {
    let daemon = Daemon::new(state, None);
    let secrets = daemon.home.root().join("secrets.toml");
    std::fs::write(&secrets, "github_token = \"ghp_test_token_0123\"\n").unwrap();
    std::fs::set_permissions(&secrets, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let (notices, deliveries) = tokio::sync::mpsc::channel(8);
    owner.parts.notices = notices;
    let prompts = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts");
    let language = owner.parts.settings.config.language();
    let pulls = Pulls::new(
        Arc::new(
            agent_runtime::autopilot_prompts::AutopilotPrompts::load(&prompts, language)
                .await
                .unwrap(),
        ),
        Arc::new(
            agent_runtime::checks_prompts::ChecksPrompts::load(&prompts, language)
                .await
                .unwrap(),
        ),
        &owner.parts.settings,
    )
    .unwrap()
    .unwrap();
    owner.set_pulls(pulls);
    (daemon, owner, deliveries)
}

/// A timed-out record of the check `slow` on the sample merge commit, with its log file made.
fn timed_out_record(daemon: &Daemon, task: &TaskId) -> StageCheckRecord {
    let log = daemon.home.stage_log(task, std::num::NonZeroU32::new(1).unwrap());
    std::fs::create_dir_all(log.parent().unwrap()).unwrap();
    std::fs::write(&log, "slow output\n").unwrap();
    StageCheckRecord::new(
        StageName::AfterPrMerged,
        "slow".parse().unwrap(),
        "0123456789abcdef0123456789abcdef01234567".parse().unwrap(),
        StageCheckResult::TimedOut,
        AbsolutePath::from_str(log.to_str().unwrap()).unwrap(),
        crate::fixtures::at(20),
    )
}

#[tokio::test]
async fn a_timed_out_check_after_the_merge_notifies_the_human() {
    let state = crate::fixtures::solo_state();
    let (daemon, mut owner, mut deliveries) = owner_with_pulls(&state).await;
    let team = crate::fixtures::team_id(0);
    let lead = crate::fixtures::task(1);
    let pr = PrNumber::new(std::num::NonZeroU32::new(1).unwrap());
    let record = timed_out_record(&daemon, &lead);

    owner
        .notify_stage_failures(&team, &lead, pr, std::slice::from_ref(&record))
        .unwrap();

    let delivery = tokio::time::timeout(std::time::Duration::from_secs(1), deliveries.recv())
        .await
        .expect("a stage failure must be notified")
        .expect("the delivery channel stays open");
    let notification = delivery.notification;
    let text = format!("{}\n{}", notification.title(), notification.body());
    assert!(text.contains("Check slow after the merge of pull request 1"), "{text}");
    assert!(text.contains("slow"), "{text}");
    assert!(text.contains("timed_out"), "{text}");
    assert!(text.contains("Nothing was undone"), "{text}");
    assert!(text.contains(&record.log.as_path().display().to_string()), "{text}");
    assert!(matches!(
        deliveries.try_recv(),
        Err(tokio::sync::mpsc::error::TryRecvError::Empty)
    ));
}

#[tokio::test]
async fn a_stage_failure_without_a_github_connection_logs_that_the_human_was_not_told() {
    let daemon = Daemon::new(&crate::fixtures::solo_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let team = crate::fixtures::team_id(0);
    let lead = crate::fixtures::task(1);
    let pr = PrNumber::new(std::num::NonZeroU32::new(1).unwrap());
    let record = timed_out_record(&daemon, &lead);
    let logs = LogEvents::default();
    let _guard = tracing::subscriber::set_default(tracing_subscriber::registry().with(logs.clone()));

    owner
        .notify_stage_failures(&team, &lead, pr, std::slice::from_ref(&record))
        .unwrap();

    let rows = logs.named("notification_failed");
    assert_eq!(rows.len(), 1, "{rows:?}");
}

#[tokio::test]
async fn passing_checks_without_a_github_connection_log_nothing() {
    let daemon = Daemon::new(&crate::fixtures::solo_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let team = crate::fixtures::team_id(0);
    let lead = crate::fixtures::task(1);
    let pr = PrNumber::new(std::num::NonZeroU32::new(1).unwrap());
    let log = daemon.home.stage_log(&lead, std::num::NonZeroU32::new(1).unwrap());
    std::fs::create_dir_all(log.parent().unwrap()).unwrap();
    std::fs::write(&log, "passed\n").unwrap();
    let record = StageCheckRecord::new(
        StageName::AfterPrMerged,
        "fast".parse().unwrap(),
        "0123456789abcdef0123456789abcdef01234567".parse().unwrap(),
        StageCheckResult::Passed,
        AbsolutePath::from_str(log.to_str().unwrap()).unwrap(),
        crate::fixtures::at(20),
    );
    let logs = LogEvents::default();
    let _guard = tracing::subscriber::set_default(tracing_subscriber::registry().with(logs.clone()));

    owner
        .notify_stage_failures(&team, &lead, pr, std::slice::from_ref(&record))
        .unwrap();

    assert_eq!(logs.named("notification_failed").len(), 0);
}

#[tokio::test]
async fn a_merge_without_a_reported_commit_logs_that_the_after_merge_checks_are_skipped() {
    let daemon = Daemon::new(&crate::fixtures::solo_state(), None);
    daemon.rules("[repo.stages]\nafter_pr_merged = [{ name = \"check\", run = [\"true\"] }]\n");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let team = crate::fixtures::team_id(0);
    let lead = owner.lead_of(&team).unwrap();
    let pr = PrNumber::new(std::num::NonZeroU32::new(1).unwrap());
    let logs = LogEvents::default();
    let _guard = tracing::subscriber::set_default(tracing_subscriber::registry().with(logs.clone()));

    owner.start_after_pr_merged_stage(&team, &lead, pr, None).await;

    let rows = logs.named("github_call_failed");
    assert_eq!(rows.len(), 1, "{rows:?}");
}

#[tokio::test]
async fn without_after_pr_merged_checks_a_merge_runs_no_stage() {
    let mut rig = autopilot_rig().await;
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    rig.item_where("1.1", "merged", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    rig.notification_with("is merged").await;
    rig.notification_with("is finished").await;
    rig.stop().await.unwrap();

    assert!(!rig.home.stages_file(&lead).exists());
}

/// A rules file with the `after_pr_merged` checks `checks`, each a `sh -c` script.
fn stage_rules(checks: &[(&str, &str)]) -> String {
    let mut text = String::from("[repo.stages]\nafter_pr_merged = [\n");
    for (name, script) in checks {
        let run = serde_json::to_string(script).unwrap();
        writeln!(text, "  {{ name = {name:?}, run = [\"sh\", \"-c\", {run}] }},").unwrap();
    }
    text.push_str("]\n");
    text
}

#[tokio::test]
async fn a_restart_after_the_merge_before_the_checks_end_runs_the_missing_check_once() {
    let mut rig = autopilot_rig().await;
    let started = rig.home.root().join("slow-started");
    let counter = rig.home.root().join("slow-runs");
    let slow = format!("touch {started:?}; sleep 30");
    rig.write_rules(&stage_rules(&[("slow", &slow)]));
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    rig.wait_for("the slow after-merge check to start", || started.exists())
        .await;
    let merge_commit = rig.remote_tip("main");
    rig.stop().await.unwrap();
    assert!(!rig.home.stages_file(&lead).exists());

    let quick = format!("echo run >> {counter:?}; exit 0");
    rig.write_rules(&stage_rules(&[("slow", &quick)]));
    rig.start().await;
    let records = stage_records(&rig, &lead, 1).await;
    rig.stop().await.unwrap();

    assert_eq!(records.len(), 1);
    assert_eq!(records[0].commit.as_str(), merge_commit);
    assert_eq!(records[0].outcome, StageCheckOutcome::Passed);
    assert_eq!(std::fs::read_to_string(&counter).unwrap().lines().count(), 1);
}

#[tokio::test]
async fn a_recorded_check_is_not_run_again_at_the_same_commit_after_a_restart() {
    let mut rig = autopilot_rig().await;
    let started = rig.home.root().join("second-started");
    let first_counter = rig.home.root().join("first-runs");
    let second_counter = rig.home.root().join("second-runs");
    let first = format!("echo run >> {first_counter:?}; exit 0");
    let second = format!("touch {started:?}; sleep 30");
    rig.write_rules(&stage_rules(&[("first", &first), ("second", &second)]));
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    let first_records = stage_records(&rig, &lead, 1).await;
    assert_eq!(first_records.len(), 1);
    rig.wait_for("the second after-merge check to start", || started.exists())
        .await;
    rig.stop().await.unwrap();

    let quick_second = format!("echo run >> {second_counter:?}; exit 0");
    rig.write_rules(&stage_rules(&[("first", &first), ("second", &quick_second)]));
    rig.start().await;
    let records = stage_records(&rig, &lead, 2).await;
    rig.stop().await.unwrap();

    assert_eq!(records.len(), 2);
    assert_eq!(records[0].check.as_str(), "first");
    assert_eq!(records[1].check.as_str(), "second");
    assert_eq!(std::fs::read_to_string(&first_counter).unwrap().lines().count(), 1);
    assert_eq!(std::fs::read_to_string(&second_counter).unwrap().lines().count(), 1);
}

#[tokio::test]
async fn an_item_merged_before_the_window_is_ignored_after_a_restart() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work"),
            normal("claude-2", "work"),
            investigator("inv-r1", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-r2", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        5,
        false,
    )
    .await;
    std::fs::write(rig.repo.join(".git/info/exclude"), ".fake-*\n").unwrap();
    let started = rig.home.root().join("old-started");
    let counter = rig.home.root().join("stage-runs");
    let slow = format!("touch {started:?}; sleep 30");
    rig.write_rules(&stage_rules(&[("old", &slow)]));
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let old_lead = tasks[0].clone();

    rig.wait_for("the old after-merge check to start", || started.exists())
        .await;
    rig.stop().await.unwrap();
    rig.advance_history_days(2);

    let quick = format!("git rev-parse HEAD >> {counter:?}; exit 0");
    rig.write_rules(&stage_rules(&[("old", &quick)]));
    rig.start().await;
    rig.advance_history_days(2);
    rig.notification_with("Team removed").await;
    rig.stop().await.unwrap();

    assert!(!rig.home.stages_file(&old_lead).exists());
    assert!(!counter.exists());
}

/// Adds a two-parent merge commit with `message` on top of the remote `main` branch and returns its hash.
fn add_merge_commit(rig: &Rig, message: &str) -> String {
    let main = rig.remote_tip("main");
    let tree = super::rig::git(&rig.origin, &["rev-parse", &format!("{main}^{{tree}}")]);
    let side = super::rig::git(&rig.origin, &["commit-tree", &tree, "-p", &main, "-m", "Side branch"]);
    let merged = super::rig::git(
        &rig.origin,
        &["commit-tree", &tree, "-p", &main, "-p", &side, "-m", message],
    );
    super::rig::git(&rig.origin, &["update-ref", "refs/heads/main", &merged]);
    merged
}

/// Adds a one-parent commit with `message` on top of the remote `main` branch and returns its hash.
fn add_ordinary_commit(rig: &Rig, message: &str) -> String {
    let main = rig.remote_tip("main");
    let tree = super::rig::git(&rig.origin, &["rev-parse", &format!("{main}^{{tree}}")]);
    let commit = super::rig::git(&rig.origin, &["commit-tree", &tree, "-p", &main, "-m", message]);
    super::rig::git(&rig.origin, &["update-ref", "refs/heads/main", &commit]);
    commit
}

/// Removes the history of `rig` so that a restart has to find the merge commit on the base branch.
fn remove_history(rig: &Rig) {
    let history = rig.home.history_file();
    std::fs::remove_file(&history).unwrap();
    for suffix in ["-wal", "-shm"] {
        let mut path = history.clone().into_os_string();
        path.push(suffix);
        let path = std::path::PathBuf::from(path);
        if path.exists() {
            std::fs::remove_file(path).unwrap();
        }
    }
}

/// The log layer that records the daemon log rows a test waits for in the history.
fn log_layer(rig: &Rig) -> agent_runtime::history::HistoryLayer {
    agent_runtime::history::HistoryLayer::deferred(
        agent_core::log::LogLevel::Info,
        rig.history_test_clock(),
        agent_core::config::Secrets::default(),
    )
}

/// Waits until the daemon log has a row with `event` whose message contains `needle`.
async fn wait_for_log(rig: &Rig, event: agent_core::log::LogEvent, needle: &str) {
    rig.wait_for(&format!("a log row {event:?} with {needle:?}"), || {
        agent_runtime::history::Reader::open(&rig.home.history_file())
            .and_then(|reader| reader.daemon_logs())
            .is_ok_and(|rows| {
                rows.iter()
                    .any(|row| row.event() == event && row.message().contains(needle))
            })
    })
    .await;
}

/// Runs an item to a merge with a slow after-merge check and stops the daemon while that check is running.
async fn stop_while_after_merge_check_runs(rig: &mut Rig, marker: &str) -> TaskId {
    let started = rig.home.root().join(marker);
    let slow = format!("touch {started:?}; sleep 30");
    rig.write_rules(&stage_rules(&[("slow", &slow)]));
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();
    rig.wait_for("the slow after-merge check to start", || started.exists())
        .await;
    rig.stop().await.unwrap();
    lead
}

#[tokio::test]
async fn the_after_merge_checks_fall_back_to_the_exact_merge_commit_of_the_pull_request() {
    let mut rig = autopilot_rig().await;
    let lead = stop_while_after_merge_check_runs(&mut rig, "fallback-started").await;

    add_merge_commit(&rig, "Merge pull request #10 from octo/ten");
    add_merge_commit(&rig, "Merge pull request #100 from octo/hundred");
    let merge = add_merge_commit(&rig, "Merge pull request #1 from octo/one");
    add_ordinary_commit(&rig, "Mention #1 in passing");
    remove_history(&rig);
    let state_path = rig.home.state_file();
    let mut state: serde_json::Value = serde_json::from_slice(&std::fs::read(&state_path).unwrap()).unwrap();
    let team = &mut state["teams"][0];
    for item in team["items"].as_array_mut().unwrap() {
        if let Some(completion) = item.get_mut("phase").and_then(|phase| phase.get_mut("completion")) {
            completion["merged_head"] = json!(null);
            completion["merge_commit"] = json!(null);
        }
    }
    for round in team["rounds"].as_array_mut().unwrap() {
        round["merge_receipt"] = json!(null);
    }
    std::fs::write(&state_path, serde_json::to_vec(&state).unwrap()).unwrap();
    let head = rig.home.root().join("fallback-head");
    let script = format!("git rev-parse HEAD > {}; exit 0", head.display());
    rig.write_rules(&after_merge_rules("head", &script));
    rig.start_with_log_layer(log_layer(&rig)).await;
    let records = stage_records(&rig, &lead, 1).await;
    rig.stop().await.unwrap();

    assert_eq!(records.len(), 1);
    assert_eq!(records[0].commit.as_str(), merge);
    assert_eq!(std::fs::read_to_string(&head).unwrap().trim(), merge);
}

#[tokio::test]
async fn a_longer_pull_request_number_is_not_the_merge_commit_of_pull_request_one_after_a_restart() {
    let mut rig = autopilot_rig().await;
    let lead = stop_while_after_merge_check_runs(&mut rig, "collide-started").await;

    add_merge_commit(&rig, "Merge pull request #10 from octo/ten");
    add_merge_commit(&rig, "Merge pull request #100 from octo/hundred");
    remove_history(&rig);
    let state_path = rig.home.state_file();
    let mut state: serde_json::Value = serde_json::from_slice(&std::fs::read(&state_path).unwrap()).unwrap();
    let team = &mut state["teams"][0];
    for item in team["items"].as_array_mut().unwrap() {
        if let Some(completion) = item.get_mut("phase").and_then(|phase| phase.get_mut("completion")) {
            completion["merged_head"] = json!(null);
            completion["merge_commit"] = json!(null);
        }
    }
    for round in team["rounds"].as_array_mut().unwrap() {
        round["merge_receipt"] = json!(null);
    }
    std::fs::write(&state_path, serde_json::to_vec(&state).unwrap()).unwrap();
    let counter = rig.home.root().join("collide-runs");
    let quick = format!("echo run >> {counter:?}; exit 0");
    rig.write_rules(&stage_rules(&[("slow", &quick)]));
    rig.start_with_log_layer(log_layer(&rig)).await;
    wait_for_log(
        &rig,
        agent_core::log::LogEvent::GitCallFailed,
        "no unambiguous merge commit is known for the merged pull request",
    )
    .await;
    rig.stop().await.unwrap();

    assert!(!rig.home.stages_file(&lead).exists());
    assert!(!counter.exists());
}

#[tokio::test]
async fn pull_request_12_is_not_taken_for_the_newer_pull_request_123_after_a_restart() {
    let mut rig = autopilot_rig().await;
    for index in 0..11 {
        rig.github.foreign_pull(&format!("foreign-{index}"));
    }
    let lead = stop_while_after_merge_check_runs(&mut rig, "pr12-started").await;

    add_merge_commit(&rig, "Merge pull request #123 from octo/hundred-twenty-three");
    let merge = add_merge_commit(&rig, "Merge pull request #12 from octo/twelve");
    remove_history(&rig);
    let state_path = rig.home.state_file();
    let mut state: serde_json::Value = serde_json::from_slice(&std::fs::read(&state_path).unwrap()).unwrap();
    let team = &mut state["teams"][0];
    for item in team["items"].as_array_mut().unwrap() {
        if let Some(completion) = item.get_mut("phase").and_then(|phase| phase.get_mut("completion")) {
            completion["merged_head"] = json!(null);
            completion["merge_commit"] = json!(null);
        }
    }
    for round in team["rounds"].as_array_mut().unwrap() {
        round["merge_receipt"] = json!(null);
    }
    std::fs::write(&state_path, serde_json::to_vec(&state).unwrap()).unwrap();
    let head = rig.home.root().join("pr12-head");
    let script = format!("git rev-parse HEAD > {}; exit 0", head.display());
    rig.write_rules(&after_merge_rules("head", &script));
    rig.start_with_log_layer(log_layer(&rig)).await;
    let records = stage_records(&rig, &lead, 1).await;
    rig.stop().await.unwrap();

    assert_eq!(records.len(), 1);
    assert_eq!(records[0].commit.as_str(), merge);
    assert_eq!(std::fs::read_to_string(&head).unwrap().trim(), merge);
}

#[tokio::test]
async fn an_ordinary_commit_mentioning_the_pull_request_is_not_its_merge_commit_after_a_restart() {
    let mut rig = autopilot_rig().await;
    let lead = stop_while_after_merge_check_runs(&mut rig, "ordinary-started").await;

    add_ordinary_commit(&rig, "Mention #1 in passing");
    add_ordinary_commit(&rig, "Merge pull request #1 from octo/one");
    add_ordinary_commit(&rig, "Unrelated change");
    remove_history(&rig);
    let state_path = rig.home.state_file();
    let mut state: serde_json::Value = serde_json::from_slice(&std::fs::read(&state_path).unwrap()).unwrap();
    let team = &mut state["teams"][0];
    for item in team["items"].as_array_mut().unwrap() {
        if let Some(completion) = item.get_mut("phase").and_then(|phase| phase.get_mut("completion")) {
            completion["merged_head"] = json!(null);
            completion["merge_commit"] = json!(null);
        }
    }
    for round in team["rounds"].as_array_mut().unwrap() {
        round["merge_receipt"] = json!(null);
    }
    std::fs::write(&state_path, serde_json::to_vec(&state).unwrap()).unwrap();
    let counter = rig.home.root().join("ordinary-runs");
    let quick = format!("echo run >> {counter:?}; exit 0");
    rig.write_rules(&stage_rules(&[("slow", &quick)]));
    rig.start_with_log_layer(log_layer(&rig)).await;
    wait_for_log(
        &rig,
        agent_core::log::LogEvent::GitCallFailed,
        "no unambiguous merge commit is known for the merged pull request",
    )
    .await;
    rig.stop().await.unwrap();

    assert!(!rig.home.stages_file(&lead).exists());
    assert!(!counter.exists());
}

#[tokio::test]
async fn two_merge_commits_for_the_same_pull_request_are_ambiguous_and_skipped_after_a_restart() {
    let mut rig = autopilot_rig().await;
    let lead = stop_while_after_merge_check_runs(&mut rig, "ambiguous-started").await;

    add_merge_commit(&rig, "Merge pull request #1 from octo/one");
    add_merge_commit(&rig, "Merge pull request #1 from octo/two");
    remove_history(&rig);
    let state_path = rig.home.state_file();
    let mut state: serde_json::Value = serde_json::from_slice(&std::fs::read(&state_path).unwrap()).unwrap();
    let team = &mut state["teams"][0];
    for item in team["items"].as_array_mut().unwrap() {
        if let Some(completion) = item.get_mut("phase").and_then(|phase| phase.get_mut("completion")) {
            completion["merged_head"] = json!(null);
            completion["merge_commit"] = json!(null);
        }
    }
    for round in team["rounds"].as_array_mut().unwrap() {
        round["merge_receipt"] = json!(null);
    }
    std::fs::write(&state_path, serde_json::to_vec(&state).unwrap()).unwrap();
    let counter = rig.home.root().join("ambiguous-runs");
    let quick = format!("echo run >> {counter:?}; exit 0");
    rig.write_rules(&stage_rules(&[("slow", &quick)]));
    rig.start_with_log_layer(log_layer(&rig)).await;
    wait_for_log(
        &rig,
        agent_core::log::LogEvent::GitCallFailed,
        "several commits on the base branch look like the merge commit",
    )
    .await;
    rig.stop().await.unwrap();

    assert!(!rig.home.stages_file(&lead).exists());
    assert!(!counter.exists());
}

/// A rules file with one `after_pr_merged` check `name` that runs `script` and asks the human when it fails.
fn after_merge_ask_rules(name: &str, script: &str) -> String {
    let run = serde_json::to_string(script).unwrap();
    format!(
        "[repo.stages]\nafter_pr_merged = [{{ name = {name:?}, run = [\"sh\", \"-c\", {run}], on_fail = \"ask_human\" }}]\n"
    )
}

/// A rig with two agents, so that a team of two items can have both items merged.
async fn two_agent_rig() -> Rig {
    let rig = Rig::new(
        &[
            investigator("claude-1", "integrate"),
            normal("claude-2", "work"),
            investigator("inv-r1", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-r2", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        5,
        false,
    )
    .await;
    std::fs::write(rig.repo.join(".git/info/exclude"), ".fake-*\n").unwrap();
    rig
}

/// Waits until question `number` of `lead` is written and is the open question, and returns its text.
async fn wait_for_after_merge_question(rig: &Rig, lead: &TaskId, number: u32) -> String {
    let path = rig.home.questions_file(lead, NonZeroU32::new(number).unwrap());
    rig.wait_for(&format!("after-merge question {number} of {lead}"), || path.exists())
        .await;
    rig.state_where(&format!("the lead {lead} to wait for question {number}"), |state| {
        state.find_task(lead).is_some_and(|found| {
            found.member.status() == TaskStatus::Questions
                && found
                    .member
                    .open_question()
                    .is_some_and(|question| question.number().get() == number)
        })
    })
    .await;
    std::fs::read_to_string(&path).unwrap()
}

/// Sends the answer `text` to question `number` of `task` through the socket, as `agent answer` does, and asserts it
/// was applied.
async fn answer_after_merge(rig: &Rig, task: &TaskId, number: u32, text: &str) {
    let answers = AnswerList::try_from(vec![AnswerInput {
        question: NonZeroU32::MIN,
        verdict: Verdict::from_text(text).unwrap().unwrap(),
    }])
    .unwrap();
    let reply = Connection::connect(&rig.home.socket_file())
        .await
        .unwrap()
        .request(
            Client::Cli,
            Command::Answer(AnswerRequest {
                task: task.clone(),
                number: NonZeroU32::new(number).unwrap(),
                answers,
            }),
        )
        .await
        .unwrap();
    assert!(matches!(reply, Reply::Applied { .. }), "{reply:?}");
}

/// Sends a status request, so that a restarted owner has finished its recovery, and returns the recovered state.
async fn status_after_restart(rig: &Rig) -> State {
    let reply = Connection::connect(&rig.home.socket_file())
        .await
        .unwrap()
        .request(Client::Cli, Command::Status(StatusRequest { target: None }))
        .await
        .unwrap();
    assert!(matches!(reply, Reply::Teams { .. }), "{reply:?}");
    rig.state()
}

/// Waits until the saved stage records of `task` hold a passed check and returns them.
async fn stage_records_until_passed(rig: &Rig, task: &TaskId) -> Vec<StageCheckRecord> {
    rig.wait_for(&format!("a passed stage record of {task}"), || {
        std::fs::read(rig.home.stages_file(task))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Vec<StageCheckRecord>>(&bytes).ok())
            .is_some_and(|records| records.iter().any(|record| record.outcome == StageCheckOutcome::Passed))
    })
    .await;
    serde_json::from_slice(&std::fs::read(rig.home.stages_file(task)).unwrap()).unwrap()
}

/// A rules file with the `ask_human` after-merge check `publish-check`, which fails until the file `marker` exists.
fn marker_rules(marker: &std::path::Path) -> String {
    after_merge_ask_rules(
        "publish-check",
        &format!("test -f {marker:?}", marker = marker.display()),
    )
}

#[tokio::test]
async fn an_after_merge_failure_with_ask_human_asks_the_lead() {
    let mut rig = autopilot_rig().await;
    rig.write_rules(&after_merge_ask_rules("publish-check", "exit 3"));
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    let text = wait_for_after_merge_question(&rig, &lead, 1).await;
    let records = stage_records(&rig, &lead, 1).await;
    let notifications = rig.notifications();
    let state = rig.state();
    rig.stop().await.unwrap();

    assert!(text.contains(&format!("# Questions — {lead}")), "{text}");
    assert!(text.contains("publish-check"), "{text}");
    assert!(text.contains("failed"), "{text}");
    assert!(text.contains(&format!("team {team}")), "{text}");
    assert!(text.contains("a) Run the failed checks again."), "{text}");
    assert!(text.contains("b) Do nothing."), "{text}");
    assert!(text.contains("**Verdict:**"), "{text}");
    assert_eq!(records[0].outcome, StageCheckOutcome::Failed);
    assert!(
        !notifications
            .iter()
            .any(|note| note.contains("Check publish-check after the merge of pull request 1")),
        "the question replaces the failure notice: {notifications:?}"
    );
    let team_state = state.team(&team).expect("team in state");
    let round = team_state.rounds().last().expect("last round");
    assert_eq!(round.ended(), Some(RoundEnd::Merged));
}

#[tokio::test]
async fn an_after_merge_failure_with_notify_asks_nobody() {
    let mut rig = autopilot_rig().await;
    rig.write_rules(&after_merge_rules("publish-check", "exit 3"));
    rig.start().await;
    let (_team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    rig.notification_with("Check publish-check after the merge of pull request 1")
        .await;
    let asked = rig.home.questions_file(&lead, NonZeroU32::MIN).exists();
    rig.stop().await.unwrap();

    assert!(!asked, "notify keeps the old notice and asks nobody");
}

#[tokio::test]
async fn answering_a_after_merge_question_runs_the_failed_check_again() {
    let mut rig = autopilot_rig().await;
    let marker = rig.home.root().join("pass-now");
    rig.write_rules(&marker_rules(&marker));
    rig.start().await;
    let (_team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    wait_for_after_merge_question(&rig, &lead, 1).await;
    std::fs::write(&marker, "").unwrap();
    answer_after_merge(&rig, &lead, 1, "a").await;
    let records = stage_records_until_passed(&rig, &lead).await;
    rig.stop().await.unwrap();

    assert_eq!(records.len(), 1, "the rerun replaces the failed record of its check");
    assert_eq!(records[0].check.as_str(), "publish-check");
    assert_eq!(records[0].outcome, StageCheckOutcome::Passed);
    assert!(!rig.home.questions_file(&lead, NonZeroU32::new(2).unwrap()).exists());
}

#[tokio::test]
async fn answering_b_after_merge_question_dismisses_it_and_runs_nothing_again() {
    let mut rig = autopilot_rig().await;
    rig.write_rules(&after_merge_ask_rules("publish-check", "exit 3"));
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    wait_for_after_merge_question(&rig, &lead, 1).await;
    answer_after_merge(&rig, &lead, 1, "b").await;
    let state = rig
        .state_where("the lead to have no open question after b", |state| {
            state
                .find_task(&lead)
                .is_some_and(|found| found.member.open_question().is_none())
        })
        .await;
    let records = stage_records(&rig, &lead, 1).await;
    rig.stop().await.unwrap();

    assert_eq!(records.len(), 1, "b runs no check again");
    assert!(!rig.home.questions_file(&lead, NonZeroU32::new(2).unwrap()).exists());
    let team_state = state.team(&team).expect("team in state");
    let round = team_state.rounds().last().expect("last round");
    assert_eq!(round.ended(), Some(RoundEnd::Merged), "the merged round is not changed");
}

#[tokio::test]
async fn an_after_merge_failure_waits_while_the_lead_has_a_question_open() {
    let mut rig = two_agent_rig().await;
    let fail_now = rig.home.root().join("fail-now");
    let script = format!("while ! test -e {}; do sleep 0.05; done; exit 3", fail_now.display());
    rig.write_rules(&after_merge_ask_rules("publish-check", &script));
    rig.start().await;
    let (_team, tasks) = rig
        .run(&["claude-1", "claude-2"], PARALLEL, MergeMode::Autopilot, None)
        .await;
    let lead = tasks[0].clone();
    rig.item_where("2.1", "item 2.1 to be merged", |phase| {
        matches!(phase, ItemPhase::Done { .. })
    })
    .await;
    std::fs::write(&fail_now, "").unwrap();

    wait_for_after_merge_question(&rig, &lead, 1).await;
    stage_records(&rig, &lead, 2).await;
    let second_asked = rig.home.questions_file(&lead, NonZeroU32::new(2).unwrap()).exists();
    answer_after_merge(&rig, &lead, 1, "b").await;
    let second = wait_for_after_merge_question(&rig, &lead, 2).await;
    rig.stop().await.unwrap();

    assert!(
        !second_asked,
        "the second failure waits while the first question is open"
    );
    assert!(second.contains("publish-check"), "{second}");
}

#[tokio::test]
async fn a_restart_keeps_a_deferred_after_merge_failure_until_the_lead_rests() {
    let mut rig = two_agent_rig().await;
    let fail_now = rig.home.root().join("fail-now");
    let script = format!("while ! test -e {}; do sleep 0.05; done; exit 3", fail_now.display());
    rig.write_rules(&after_merge_ask_rules("publish-check", &script));
    rig.start().await;
    let (_team, tasks) = rig
        .run(&["claude-1", "claude-2"], PARALLEL, MergeMode::Autopilot, None)
        .await;
    let lead = tasks[0].clone();
    rig.item_where("2.1", "item 2.1 to be merged", |phase| {
        matches!(phase, ItemPhase::Done { .. })
    })
    .await;
    std::fs::write(&fail_now, "").unwrap();

    wait_for_after_merge_question(&rig, &lead, 1).await;
    stage_records(&rig, &lead, 2).await;
    rig.stop().await.unwrap();

    rig.start().await;
    let state = status_after_restart(&rig).await;
    let found = state.find_task(&lead).expect("lead after restart");
    assert_eq!(
        found.member.open_question().map(|question| question.number().get()),
        Some(1)
    );
    assert!(!rig.home.questions_file(&lead, NonZeroU32::new(2).unwrap()).exists());
    answer_after_merge(&rig, &lead, 1, "b").await;
    let second = wait_for_after_merge_question(&rig, &lead, 2).await;
    rig.stop().await.unwrap();

    assert!(second.contains("publish-check"), "{second}");
}

#[tokio::test]
async fn a_restart_during_a_retry_answer_runs_the_failed_check_once() {
    let mut rig = autopilot_rig().await;
    let marker = rig.home.root().join("pass-now");
    rig.write_rules(&marker_rules(&marker));
    rig.start().await;
    let (_team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    wait_for_after_merge_question(&rig, &lead, 1).await;
    std::fs::write(&marker, "").unwrap();
    answer_after_merge(&rig, &lead, 1, "a").await;
    rig.stop().await.unwrap();

    rig.start().await;
    status_after_restart(&rig).await;
    let records = stage_records_until_passed(&rig, &lead).await;
    rig.stop().await.unwrap();

    assert_eq!(
        records.len(),
        1,
        "the retry replaces the failed record once, restart or not"
    );
    assert_eq!(records[0].outcome, StageCheckOutcome::Passed);
    assert!(!rig.home.questions_file(&lead, NonZeroU32::new(2).unwrap()).exists());
}

#[tokio::test]
async fn a_member_published_after_merge_failure_is_asked_and_rerun_in_its_own_records() {
    let mut rig = two_agent_rig().await;
    let marker = rig.home.root().join("pass-now");
    rig.write_rules(&format!(
        "[repo]\npublication = \"per-item\"\n{}",
        marker_rules(&marker)
    ));
    rig.start().await;
    let (_team, tasks) = rig
        .run(&["claude-1", "claude-2"], PARALLEL, MergeMode::Autopilot, None)
        .await;
    let lead = tasks[0].clone();
    let publisher = tasks[1].clone();
    rig.item_where("2.1", "item 2.1 to be merged", |phase| {
        matches!(phase, ItemPhase::Done { .. })
    })
    .await;

    let text = wait_for_after_merge_question(&rig, &lead, 1).await;
    let failed = stage_records(&rig, &publisher, 1).await;
    let lead_has_records = rig.home.stages_file(&lead).exists();
    std::fs::write(&marker, "").unwrap();
    answer_after_merge(&rig, &lead, 1, "a").await;
    let commit = failed[0].commit.clone();
    let path = rig.home.stages_file(&publisher);
    rig.wait_for("the rerun of the failed commit in the publisher's records", || {
        std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Vec<StageCheckRecord>>(&bytes).ok())
            .is_some_and(|records| {
                records
                    .iter()
                    .any(|record| record.commit == commit && record.outcome == StageCheckOutcome::Passed)
            })
    })
    .await;
    let rerun: Vec<StageCheckRecord> = stage_records(&rig, &publisher, 1)
        .await
        .into_iter()
        .filter(|record| record.commit == commit)
        .collect();
    rig.stop().await.unwrap();

    assert!(text.contains("publish-check"), "{text}");
    assert_eq!(failed[0].outcome, StageCheckOutcome::Failed);
    assert!(
        !lead_has_records,
        "the lead's own records are not written for a member's check"
    );
    assert_eq!(
        rerun.len(),
        1,
        "the rerun replaces the failed record in the publisher's file"
    );
    assert_eq!(rerun[0].outcome, StageCheckOutcome::Passed);
}

#[tokio::test]
async fn a_failed_check_whose_sidecar_was_lost_is_asked_again_after_a_restart() {
    let mut rig = autopilot_rig().await;
    rig.write_rules(&after_merge_ask_rules("publish-check", "exit 3"));
    rig.start().await;
    let (_team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    wait_for_after_merge_question(&rig, &lead, 1).await;
    std::fs::remove_file(rig.home.after_merge_question_file(&lead)).unwrap();
    rig.stop().await.unwrap();

    rig.start().await;
    status_after_restart(&rig).await;
    answer_after_merge(&rig, &lead, 1, "b").await;
    let text = wait_for_after_merge_question(&rig, &lead, 2).await;
    rig.stop().await.unwrap();

    assert!(text.contains("publish-check"), "{text}");
}

#[tokio::test]
async fn a_dismissed_after_merge_failure_is_not_asked_again_after_a_restart() {
    let mut rig = autopilot_rig().await;
    rig.write_rules(&after_merge_ask_rules("publish-check", "exit 3"));
    rig.start().await;
    let (_team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    wait_for_after_merge_question(&rig, &lead, 1).await;
    answer_after_merge(&rig, &lead, 1, "b").await;
    rig.stop().await.unwrap();

    rig.start().await;
    status_after_restart(&rig).await;
    let asked_again = rig.home.questions_file(&lead, NonZeroU32::new(2).unwrap()).exists();
    rig.stop().await.unwrap();

    assert!(!asked_again, "a dismissed failure is not asked again after a restart");
}

/// Holds the channel consumers of a stepped owner, so that the owner's sends do not fail.
struct Stepped {
    /// The production owner, driven method by method: no scheduling loop runs.
    owner: Owner,
    /// The history writer to drain before the test ends.
    writer: Option<Writer>,
    /// Notices are retained for the whole test.
    _notices: mpsc::Receiver<crate::daemon::notifier::Delivery>,
    /// Events are retained for the whole test.
    _events: broadcast::Receiver<agent_core::protocol::Event>,
}

/// Opens a production owner over the stopped rig's home, without its scheduling loop.
async fn stepped(rig: &Rig) -> Stepped {
    let store = open_store(rig).await;
    let settings = Arc::new(Settings::load(&rig.home).await.unwrap());
    let prompts = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts");
    let language = settings.config.language();
    let texts = Arc::new(HarnessPrompts::load(&prompts, language).await.unwrap());
    let opened = crate::daemon::history::open(&settings, &rig.home).await;
    let engine = RunEngine::new(EngineParts {
        store: Arc::clone(&store),
        texts: Arc::clone(&texts),
        config: Arc::new(settings.config.clone()),
        secrets: Arc::new(settings.secrets.clone()),
        supervisor: Supervisor::new(MAX_RUNS),
        clock: rig.history_test_clock(),
        local_offset: time::UtcOffset::UTC,
        timings: RunTimings {
            poll: std::time::Duration::from_millis(20),
            hang: std::time::Duration::from_secs(20),
            stop_grace: std::time::Duration::from_secs(5),
        },
        agent_binary_dir: agent_core::config::AbsolutePath::from_str("/opt/bin").unwrap(),
    })
    .with_history(opened.history.clone());
    let (notices, deliveries) = mpsc::channel(64);
    let (events, kept) = broadcast::channel(64);
    let pulls = Pulls::new(
        Arc::new(AutopilotPrompts::load(&prompts, language).await.unwrap()),
        Arc::new(ChecksPrompts::load(&prompts, language).await.unwrap()),
        &settings,
    )
    .unwrap()
    .unwrap();
    let parts = OwnerParts {
        state: store.load().await.unwrap(),
        team_texts: Arc::new(TeamPrompts::load(&prompts, language).await.unwrap()),
        question_texts: Arc::new(QuestionsPrompts::load(&prompts, language).await.unwrap()),
        rules: Arc::new(PromptLoader::load(&prompts, language).await.unwrap()),
        bus: AgentBus::new(
            settings.config.binaries().agentbus.clone(),
            rig.home.absolute_root().clone(),
        ),
        opens: None,
        engine,
        clock: rig.history_test_clock(),
        rng: StdRng::seed_from_u64(88),
        notices,
        events,
        zone: agent_core::local_time::Zone::Fixed(time::UtcOffset::UTC),
        tick: std::time::Duration::from_millis(25),
        store,
        notifier: agent_runtime::notify::Notifier::from_config(
            settings.config.notifications(),
            &rig.home,
            &settings.secrets,
        ),
        free_space: agent_runtime::disk::SharedFreeSpace::new(rig.free_space.clone()),
        settings,
        texts,
    };
    Stepped {
        owner: Owner::new(parts, CancellationToken::new())
            .with_history(opened.history)
            .with_pulls(pulls),
        writer: opened.writer,
        _notices: deliveries,
        _events: kept,
    }
}

#[tokio::test]
async fn a_rerun_refused_by_the_gate_is_queued_again_at_the_next_look() {
    let mut rig = autopilot_rig().await;
    let marker = rig.home.root().join("pass-now");
    rig.write_rules(&marker_rules(&marker));
    rig.start().await;
    let (_team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();
    wait_for_after_merge_question(&rig, &lead, 1).await;
    let failed = stage_records(&rig, &lead, 1).await;
    rig.stop().await.unwrap();

    let mut stepped = stepped(&rig).await;
    let (refusing, _gates) = GateQueue::new();
    let (refusing, lane) = refusing.with_stage_lane();
    drop(lane);
    stepped.owner.gate = Some(refusing);
    stepped.owner.recover().await.unwrap();
    std::fs::write(&marker, "").unwrap();
    let answers = AnswerList::try_from(vec![AnswerInput {
        question: NonZeroU32::MIN,
        verdict: Verdict::from_text("a").unwrap().unwrap(),
    }])
    .unwrap();
    let reply = stepped
        .owner
        .answer_request(
            &Client::Cli,
            AnswerRequest {
                task: lead.clone(),
                number: NonZeroU32::MIN,
                answers,
            },
            agent_core::decide::control::DecidedBy::Human,
        )
        .await
        .unwrap();
    assert!(matches!(reply, Ok((Reply::Applied { .. }, _))), "{reply:?}");
    let kept = stepped
        .owner
        .parts
        .store
        .load_after_merge_questions(&lead)
        .await
        .unwrap();
    assert_eq!(kept[0].state, AfterMergeQuestionState::RunAgain);

    let (queue, _gates) = GateQueue::new();
    let (queue, mut stage_lane) = queue.with_stage_lane();
    stepped.owner.gate = Some(queue);
    stepped.owner.look_at_every_team();
    stepped.owner.team_life().await.unwrap();
    let job = stage_lane.try_recv();
    drop(stepped.owner);
    crate::daemon::history::close(stepped.writer).await;
    let job = job.expect("the next look queues the refused rerun again");
    assert_eq!(job.stage, StageName::AfterPrMerged);
    assert_eq!(job.commit, failed[0].commit);
    assert_eq!(job.again, RunAgain::Failed);
}

#[tokio::test]
async fn a_rerun_stopped_while_pending_stays_in_the_sidecar_and_runs_again_after_a_restart() {
    let mut rig = autopilot_rig().await;
    let marker = rig.home.root().join("pass-now");
    let started = rig.home.root().join("rerun-started");
    let release = rig.home.root().join("rerun-release");
    let script =
        format!("test -f {marker:?} || exit 3; touch {started:?}; while [ ! -f {release:?} ]; do sleep 0.05; done");
    rig.write_rules(&after_merge_ask_rules("publish-check", &script));
    rig.start().await;
    let (_team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    wait_for_after_merge_question(&rig, &lead, 1).await;
    std::fs::write(&marker, "").unwrap();
    answer_after_merge(&rig, &lead, 1, "a").await;
    rig.wait_for("the rerun to start", || started.exists()).await;
    rig.stop().await.unwrap();

    let kept = open_store(&rig).await.load_after_merge_questions(&lead).await.unwrap();
    assert_eq!(kept.len(), 1, "the pending rerun keeps its entry while it runs");
    assert_eq!(kept[0].state, AfterMergeQuestionState::RunAgain);

    std::fs::remove_file(&started).unwrap();
    rig.start().await;
    status_after_restart(&rig).await;
    rig.wait_for("the rerun to start again after the restart", || started.exists())
        .await;
    std::fs::write(&release, "").unwrap();
    let records = stage_records_until_passed(&rig, &lead).await;
    rig.stop().await.unwrap();

    assert_eq!(records.len(), 1, "the rerun replaces the failed record of its check");
    assert_eq!(records[0].outcome, StageCheckOutcome::Passed);
}

#[tokio::test]
async fn a_rerun_job_that_fails_is_queued_again_at_the_next_look() {
    let mut rig = autopilot_rig().await;
    let marker = rig.home.root().join("pass-now");
    rig.write_rules(&marker_rules(&marker));
    rig.start().await;
    let (_team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();
    wait_for_after_merge_question(&rig, &lead, 1).await;
    let failed = stage_records(&rig, &lead, 1).await;
    rig.stop().await.unwrap();

    let mut stepped = stepped(&rig).await;
    let (queue, _gates) = GateQueue::new();
    let (queue, mut stage_lane) = queue.with_stage_lane();
    stepped.owner.gate = Some(queue);
    stepped.owner.recover().await.unwrap();
    std::fs::write(&marker, "").unwrap();
    let answers = AnswerList::try_from(vec![AnswerInput {
        question: NonZeroU32::MIN,
        verdict: Verdict::from_text("a").unwrap().unwrap(),
    }])
    .unwrap();
    let reply = stepped
        .owner
        .answer_request(
            &Client::Cli,
            AnswerRequest {
                task: lead.clone(),
                number: NonZeroU32::MIN,
                answers,
            },
            agent_core::decide::control::DecidedBy::Human,
        )
        .await
        .unwrap();
    assert!(matches!(reply, Ok((Reply::Applied { .. }, _))), "{reply:?}");
    let first = stage_lane.try_recv().expect("the answer queues the rerun");
    drop(first);
    let joined = stepped.owner.watch.stage_answers.join_next_with_id().await.unwrap();
    stepped.owner.stage_answer_done(joined).await.unwrap();
    let kept = stepped
        .owner
        .parts
        .store
        .load_after_merge_questions(&lead)
        .await
        .unwrap();
    assert_eq!(kept[0].state, AfterMergeQuestionState::RunAgain);

    stepped.owner.look_at_every_team();
    stepped.owner.team_life().await.unwrap();
    let second = stage_lane.try_recv();
    drop(stepped.owner);
    crate::daemon::history::close(stepped.writer).await;
    let second = second.expect("the next look queues the failed rerun again");
    assert_eq!(second.stage, StageName::AfterPrMerged);
    assert_eq!(second.commit, failed[0].commit);
    assert_eq!(second.again, RunAgain::Failed);
}

#[tokio::test]
async fn a_deferred_after_merge_question_is_not_asked_of_a_lead_that_is_done() {
    let mut rig = autopilot_rig().await;
    let marker = rig.home.root().join("pass-now");
    rig.write_rules(&marker_rules(&marker));
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();
    wait_for_after_merge_question(&rig, &lead, 1).await;
    answer_after_merge(&rig, &lead, 1, "b").await;
    rig.state_where("the lead to be done", |state| {
        state
            .find_task(&lead)
            .is_some_and(|found| found.member.status() == TaskStatus::Done)
    })
    .await;
    rig.stop().await.unwrap();

    // A failure kept as deferred for the done lead: the same entry as the dismissed one, waiting to be asked.
    let store = open_store(&rig).await;
    let mut questions = store.load_after_merge_questions(&lead).await.unwrap();
    for question in &mut questions {
        question.state = AfterMergeQuestionState::Deferred;
    }
    store.save_after_merge_questions(&lead, &questions).await.unwrap();
    drop(store);

    let mut stepped = stepped(&rig).await;
    stepped.owner.recover_after_merge_questions().await.unwrap();
    let kept = stepped
        .owner
        .parts
        .store
        .load_after_merge_questions(&lead)
        .await
        .unwrap();
    drop(stepped.owner);
    crate::daemon::history::close(stepped.writer).await;

    assert_eq!(
        kept[0].state,
        AfterMergeQuestionState::Deferred,
        "a done lead takes no question"
    );
    assert_eq!(kept[0].team, team);
    assert!(!rig.home.questions_file(&lead, NonZeroU32::new(2).unwrap()).exists());
}

#[tokio::test]
async fn an_answer_written_while_the_daemon_is_stopped_does_not_queue_the_lead_again() {
    let mut rig = autopilot_rig().await;
    rig.write_rules(&after_merge_ask_rules("publish-check", "exit 3"));
    rig.start().await;
    let (_team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();
    wait_for_after_merge_question(&rig, &lead, 1).await;
    rig.stop().await.unwrap();

    // The human answers `b` in the file while the daemon is stopped.
    let path = rig.home.questions_file(&lead, NonZeroU32::MIN);
    let file = agent_core::questions::QuestionsFile::parse(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let answers = AnswerList::try_from(vec![AnswerInput {
        question: NonZeroU32::MIN,
        verdict: Verdict::from_text("b").unwrap().unwrap(),
    }])
    .unwrap();
    let answered = crate::daemon::questions::apply(&file, &answers).unwrap();
    std::fs::write(&path, answered.render()).unwrap();

    let mut stepped = stepped(&rig).await;
    stepped.owner.recover().await.unwrap();
    stepped.owner.adopt_open_questions().await.unwrap();
    let status = stepped.owner.parts.state.find_task(&lead).unwrap().member.status();
    let kept = stepped
        .owner
        .parts
        .store
        .load_after_merge_questions(&lead)
        .await
        .unwrap();
    drop(stepped.owner);
    crate::daemon::history::close(stepped.writer).await;

    assert!(
        !matches!(status, TaskStatus::Queued | TaskStatus::Running),
        "the answered question queues no run of the lead: {status:?}"
    );
    assert_eq!(kept[0].state, AfterMergeQuestionState::Dismissed);
}

#[tokio::test]
async fn a_second_failing_check_of_the_same_merge_commit_joins_the_question_after_a_restart() {
    let mut rig = autopilot_rig().await;
    rig.write_rules(&after_merge_ask_rules("publish-check", "exit 3"));
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();
    wait_for_after_merge_question(&rig, &lead, 1).await;
    rig.stop().await.unwrap();

    // A second `ask_human` check of the same merge commit fails after the restart: its failure joins the question.
    let mut stepped = stepped(&rig).await;
    stepped.owner.recover().await.unwrap();
    let kept = stepped
        .owner
        .parts
        .store
        .load_after_merge_questions(&lead)
        .await
        .unwrap();
    let first = kept[0].clone();
    let second = agent_core::config::CheckName::from_str("second-check").unwrap();
    stepped
        .owner
        .keep_after_merge_question(&lead, &team, &lead, first.pr, &first.commit, vec![second.clone()])
        .await
        .unwrap();
    let joined = stepped
        .owner
        .parts
        .store
        .load_after_merge_questions(&lead)
        .await
        .unwrap();
    drop(stepped.owner);
    crate::daemon::history::close(stepped.writer).await;

    assert_eq!(joined.len(), 1, "one question per pull request and commit");
    assert!(joined[0].checks.contains(&first.checks[0]), "{:?}", joined[0].checks);
    assert!(joined[0].checks.contains(&second), "{:?}", joined[0].checks);
}

#[tokio::test]
async fn answering_a_reruns_only_the_checks_of_its_question_beside_a_notify_check() {
    let mut rig = autopilot_rig().await;
    rig.write_rules(
        "[repo.stages]\nafter_pr_merged = [\
         { name = \"notify-check\", run = [\"sh\", \"-c\", \"exit 3\"] }, \
         { name = \"publish-check\", run = [\"sh\", \"-c\", \"exit 3\"], on_fail = \"ask_human\" }]\n",
    );
    rig.start().await;
    let (_team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();
    wait_for_after_merge_question(&rig, &lead, 1).await;
    rig.stop().await.unwrap();

    let mut stepped = stepped(&rig).await;
    let (queue, _gates) = GateQueue::new();
    let (queue, mut stage_lane) = queue.with_stage_lane();
    stepped.owner.gate = Some(queue);
    stepped.owner.recover().await.unwrap();
    let answers = AnswerList::try_from(vec![AnswerInput {
        question: NonZeroU32::MIN,
        verdict: Verdict::from_text("a").unwrap().unwrap(),
    }])
    .unwrap();
    let reply = stepped
        .owner
        .answer_request(
            &Client::Cli,
            AnswerRequest {
                task: lead.clone(),
                number: NonZeroU32::MIN,
                answers,
            },
            agent_core::decide::control::DecidedBy::Human,
        )
        .await
        .unwrap();
    assert!(matches!(reply, Ok((Reply::Applied { .. }, _))), "{reply:?}");
    let job = stage_lane.try_recv();
    drop(stepped.owner);
    crate::daemon::history::close(stepped.writer).await;

    let job = job.expect("the answer queues the rerun");
    let names: Vec<&str> = job.checks.iter().map(|check| check.name.as_str()).collect();
    assert_eq!(names, ["publish-check"], "the rerun runs the question's checks only");
}

#[tokio::test]
async fn a_restart_between_two_failing_ask_human_checks_asks_one_question_naming_both() {
    let mut rig = autopilot_rig().await;
    let started = rig.home.root().join("second-check-started");
    let slow = format!("touch {started:?}; sleep 30");
    rig.write_rules(&two_after_merge_ask_rules("exit 3", &slow));
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();
    rig.wait_for("the second after-merge check to start", || started.exists())
        .await;
    rig.stop().await.unwrap();
    assert!(!rig.home.questions_file(&lead, NonZeroU32::MIN).exists());

    // After the restart the second check fails: the question must name both failed checks.
    rig.write_rules(&two_after_merge_ask_rules("exit 3", "exit 3"));
    rig.start().await;
    let text = wait_for_after_merge_question(&rig, &lead, 1).await;
    rig.stop().await.unwrap();

    assert!(text.contains("first-check"), "{text}");
    assert!(text.contains("second-check"), "{text}");
}

#[tokio::test]
async fn a_restart_after_a_failing_ask_human_check_still_asks_it_when_the_other_check_passes() {
    let mut rig = autopilot_rig().await;
    let started = rig.home.root().join("second-check-started");
    let slow = format!("touch {started:?}; sleep 30");
    rig.write_rules(&two_after_merge_ask_rules("exit 3", &slow));
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();
    rig.wait_for("the second after-merge check to start", || started.exists())
        .await;
    rig.stop().await.unwrap();
    assert!(!rig.home.questions_file(&lead, NonZeroU32::MIN).exists());

    // After the restart the first check still fails and the second one passes: the failure of the first check is
    // not dropped, so the question names it.
    rig.write_rules(&two_after_merge_ask_rules("exit 3", "exit 0"));
    rig.start().await;
    let text = wait_for_after_merge_question(&rig, &lead, 1).await;
    rig.stop().await.unwrap();

    assert!(text.contains("first-check"), "{text}");
}

/// Rules with two `ask_human` checks of the merged pull request, `first-check` and then `second-check`.
fn two_after_merge_ask_rules(first: &str, second: &str) -> String {
    let first = serde_json::to_string(first).unwrap();
    let second = serde_json::to_string(second).unwrap();
    format!(
        "[repo.stages]\nafter_pr_merged = [\n  {{ name = \"first-check\", run = [\"sh\", \"-c\", {first}], on_fail = \"ask_human\" }},\n  {{ name = \"second-check\", run = [\"sh\", \"-c\", {second}], on_fail = \"ask_human\" }},\n]\n"
    )
}

#[tokio::test]
async fn an_answer_a_whose_checks_are_no_longer_configured_drops_the_question_at_restart() {
    let mut rig = autopilot_rig().await;
    rig.write_rules(&after_merge_ask_rules("publish-check", "exit 3"));
    rig.start().await;
    let (_team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();
    wait_for_after_merge_question(&rig, &lead, 1).await;
    rig.stop().await.unwrap();

    // The human answers `a` in the file while the daemon is stopped, and the rules no longer configure the check.
    let path = rig.home.questions_file(&lead, NonZeroU32::MIN);
    let file = agent_core::questions::QuestionsFile::parse(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let answers = AnswerList::try_from(vec![AnswerInput {
        question: NonZeroU32::MIN,
        verdict: Verdict::from_text("a").unwrap().unwrap(),
    }])
    .unwrap();
    let answered = crate::daemon::questions::apply(&file, &answers).unwrap();
    std::fs::write(&path, answered.render()).unwrap();
    rig.write_rules(&stage_rules(&[("other-check", "exit 0")]));

    let mut stepped = stepped(&rig).await;
    stepped.owner.recover().await.unwrap();
    stepped.owner.adopt_open_questions().await.unwrap();
    let kept = stepped
        .owner
        .parts
        .store
        .load_after_merge_questions(&lead)
        .await
        .unwrap();
    drop(stepped.owner);
    crate::daemon::history::close(stepped.writer).await;

    assert!(
        kept.is_empty(),
        "a rerun with no configured check is dropped, so it holds no team: {kept:?}"
    );
}

#[tokio::test]
async fn a_check_that_fails_after_its_question_was_asked_is_told_to_the_human_once() {
    let mut rig = autopilot_rig().await;
    rig.write_rules(&after_merge_ask_rules("publish-check", "exit 3"));
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();
    wait_for_after_merge_question(&rig, &lead, 1).await;
    rig.stop().await.unwrap();

    // A second `ask_human` check fails after the question was asked: its text does not name it, so the human is
    // told of it once, and a second keep of the same failure tells nothing more.
    let mut stepped = stepped(&rig).await;
    stepped.owner.recover().await.unwrap();
    let (notices, mut deliveries) = mpsc::channel(64);
    stepped.owner.parts.notices = notices;
    let kept = stepped
        .owner
        .parts
        .store
        .load_after_merge_questions(&lead)
        .await
        .unwrap();
    let first = kept[0].clone();
    let second = agent_core::config::CheckName::from_str("second-check").unwrap();
    let mut records = stepped.owner.parts.store.load_stage_records(&lead).await.unwrap();
    let failed = StageCheckRecord::new(
        StageName::AfterPrMerged,
        second.clone(),
        first.commit.clone(),
        StageCheckResult::Failed {
            exit_code: std::num::NonZeroI32::new(3).unwrap(),
        },
        records[0].log.clone(),
        crate::fixtures::at(21),
    );
    records.push(failed);
    stepped
        .owner
        .parts
        .store
        .save_stage_records(&lead, &records)
        .await
        .unwrap();
    for _ in 0..2 {
        stepped
            .owner
            .keep_after_merge_question(&lead, &team, &lead, first.pr, &first.commit, vec![second.clone()])
            .await
            .unwrap();
    }
    drop(stepped.owner);
    let mut notes = Vec::new();
    while let Ok(delivery) = deliveries.try_recv() {
        notes.push(format!(
            "{}\n{}",
            delivery.notification.title(),
            delivery.notification.body()
        ));
    }
    crate::daemon::history::close(stepped.writer).await;

    let told: Vec<&String> = notes
        .iter()
        .filter(|note| note.contains("Check second-check after the merge of pull request"))
        .collect();
    assert_eq!(told.len(), 1, "{notes:?}");
}

/// A rules file with one `after_pr_merged` check `name` that runs `script` and starts a follow-up from `fix-pr.md`.
fn after_merge_follow_up_rules(name: &str, script: &str) -> String {
    let run = serde_json::to_string(script).unwrap();
    format!(
        "[repo.stages]\nafter_pr_merged = [{{ name = {name:?}, run = [\"sh\", \"-c\", {run}], on_fail = \"follow_up_task\", follow_up = \"fix-pr.md\" }}]\n"
    )
}

/// Writes `fix-pr.md`, the task list of the follow-up checks, into the rules directory of the repository `example`.
fn write_fix_pr(rig: &Rig) {
    let rules = rig.home.rules_dir().join("example");
    std::fs::create_dir_all(&rules).unwrap();
    std::fs::write(
        rules.join("fix-pr.md"),
        "Repair the merged change.\n1. Fix the build\n[ ] 1.1 Find the broken link\n",
    )
    .unwrap();
}

/// The follow-up teams that `source` started for its merged pull requests.
fn after_merge_follow_ups(state: &State, source: &TeamId) -> Vec<TeamId> {
    state
        .teams()
        .iter()
        .filter(|team| team.follow_up_key().is_some_and(|key| key.source == *source))
        .map(|team| team.id().clone())
        .collect()
}

#[tokio::test]
async fn an_after_merge_failure_with_follow_up_starts_a_team_and_keeps_the_round() {
    let mut rig = autopilot_rig().await;
    rig.write_rules(&after_merge_follow_up_rules("publish-check", "exit 3"));
    write_fix_pr(&rig);
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    let state = rig
        .state_where("a follow-up team of the merged pull request", |state| {
            !after_merge_follow_ups(state, &team).is_empty()
        })
        .await;
    let follow = after_merge_follow_ups(&state, &team)[0].clone();
    let list = state.team(&follow).unwrap().task_list().text().to_owned();
    let source = state.team(&team).unwrap();
    let round = source.rounds().last().expect("last round");
    let asked = rig.home.questions_file(&lead, NonZeroU32::MIN).exists();
    rig.notification_with("started to follow up check publish-check of pull request 1")
        .await;
    let notes = rig.notifications();
    rig.stop().await.unwrap();

    assert!(list.contains("Repair the merged change.\n"), "{list}");
    assert!(
        list.contains("pull request 1"),
        "the brief names the pull request: {list}"
    );
    assert_eq!(round.ended(), Some(RoundEnd::Merged));
    assert!(source.acceptance().is_none(), "the source team is not accepted");
    assert!(!asked, "a follow-up asks nobody");
    let started: Vec<&String> = notes
        .iter()
        .filter(|note| note.contains("started to follow up check publish-check of pull request 1"))
        .collect();
    assert_eq!(started.len(), 1, "one notice of the started follow-up: {notes:?}");
    assert!(started[0].contains("is not changed"), "{}", started[0]);
}

#[tokio::test]
async fn an_after_merge_failure_with_notify_is_as_before() {
    let mut rig = autopilot_rig().await;
    rig.write_rules(&after_merge_rules("publish-check", "exit 3"));
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    rig.notification_with("Check publish-check after the merge of pull request 1")
        .await;
    let asked = rig.home.questions_file(&lead, NonZeroU32::MIN).exists();
    let state = rig.state();
    rig.stop().await.unwrap();

    assert!(!asked, "notify asks nobody");
    assert!(
        after_merge_follow_ups(&state, &team).is_empty(),
        "notify starts no team"
    );
}

#[tokio::test]
async fn answering_c_starts_a_follow_up_with_the_humans_text() {
    let mut rig = autopilot_rig().await;
    rig.write_rules(&after_merge_ask_rules("publish-check", "exit 3"));
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    let text = wait_for_after_merge_question(&rig, &lead, 1).await;
    assert!(
        text.contains("c) Start a follow-up task with your text, answered as `c <text>`."),
        "{text}"
    );
    answer_after_merge(&rig, &lead, 1, "c Repair the site build").await;
    let state = rig
        .state_where("a follow-up team of the answer c", |state| {
            !after_merge_follow_ups(state, &team).is_empty()
        })
        .await;
    let follow = after_merge_follow_ups(&state, &team)[0].clone();
    let list = state.team(&follow).unwrap().task_list().text().to_owned();
    rig.stop().await.unwrap();

    assert!(list.contains("[ ] 1.1 Repair the site build"), "{list}");
    assert!(list.contains("pull request 1"), "{list}");
}

#[tokio::test]
async fn a_refused_follow_up_of_a_merged_pull_request_asks_the_human_with_the_refusal() {
    let mut rig = autopilot_rig().await;
    rig.write_rules(&after_merge_follow_up_rules("publish-check", "exit 3"));
    write_fix_pr(&rig);
    rig.start().await;
    std::fs::remove_file(rig.home.rules_dir().join("example").join("fix-pr.md")).unwrap();
    let (_team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    let text = wait_for_after_merge_question(&rig, &lead, 1).await;
    rig.stop().await.unwrap();

    assert!(text.contains("could not start"), "{text}");
    assert!(text.contains("fix-pr.md"), "the refusal names the file: {text}");
    assert!(text.contains("a) Run the failed checks again."), "{text}");
    assert!(text.contains("c) Start a follow-up task"), "{text}");
}

#[tokio::test]
async fn a_restart_before_a_c_follow_up_of_a_merged_pull_request_starts_it_once() {
    let mut rig = autopilot_rig().await;
    rig.write_rules(&after_merge_ask_rules("publish-check", "exit 3"));
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();
    wait_for_after_merge_question(&rig, &lead, 1).await;
    let records = stage_records(&rig, &lead, 1).await;
    rig.stop().await.unwrap();

    let saved = format!(
        r#"[{{"number":1,"team":"{team}","publisher":"{lead}","pr":1,"commit":"{commit}","checks":["publish-check"],"state":"follow_up","follow_up_text":"Fix the broken link"}}]"#,
        commit = records[0].commit,
    );
    std::fs::write(rig.home.after_merge_question_file(&lead), saved).unwrap();
    rig.start().await;
    let state = rig
        .state_where("the restart to start the follow-up of the saved c answer", |state| {
            !after_merge_follow_ups(state, &team).is_empty()
        })
        .await;
    let follows = after_merge_follow_ups(&state, &team);
    let list = state.team(&follows[0]).unwrap().task_list().text().to_owned();
    rig.stop().await.unwrap();

    assert_eq!(follows.len(), 1, "one follow-up for the answer");
    assert!(list.contains("[ ] 1.1 Fix the broken link"), "{list}");
}

#[tokio::test]
async fn each_merge_commit_with_a_failed_follow_up_check_starts_its_own_follow_up_once() {
    let mut rig = two_agent_rig().await;
    rig.write_rules(&after_merge_follow_up_rules("publish-check", "exit 3"));
    write_fix_pr(&rig);
    rig.start().await;
    let (team, _tasks) = rig
        .run(&["claude-1", "claude-2"], PARALLEL, MergeMode::Autopilot, None)
        .await;

    let state = rig
        .state_where("two follow-up teams, one per merge commit", |state| {
            after_merge_follow_ups(state, &team).len() == 2
        })
        .await;
    let mut commits: Vec<String> = after_merge_follow_ups(&state, &team)
        .iter()
        .filter_map(|id| state.team(id)?.follow_up_key().map(|key| key.commit.to_string()))
        .collect();
    commits.sort();
    commits.dedup();
    rig.stop().await.unwrap();
    assert_eq!(commits.len(), 2, "each follow-up keeps its own merge commit");

    rig.start().await;
    let state = status_after_restart(&rig).await;
    rig.stop().await.unwrap();
    assert_eq!(
        after_merge_follow_ups(&state, &team).len(),
        2,
        "a restart starts no second follow-up"
    );
}

#[tokio::test]
async fn a_refused_follow_up_question_is_asked_again_with_its_refusal_after_a_restart() {
    let mut rig = autopilot_rig().await;
    rig.write_rules(&after_merge_follow_up_rules("publish-check", "exit 3"));
    write_fix_pr(&rig);
    rig.start().await;
    std::fs::remove_file(rig.home.rules_dir().join("example").join("fix-pr.md")).unwrap();
    let (_team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();
    wait_for_after_merge_question(&rig, &lead, 1).await;
    rig.stop().await.unwrap();

    let saved = std::fs::read_to_string(rig.home.after_merge_question_file(&lead)).unwrap();
    assert!(
        saved.contains("\"refusal\""),
        "the refusal is kept in the sidecar: {saved}"
    );

    // The daemon refuses to start without the follow-up file, so the human puts it back before the restart.
    write_fix_pr(&rig);
    rig.start().await;
    let text = wait_for_after_merge_question(&rig, &lead, 1).await;
    rig.stop().await.unwrap();
    assert!(text.contains("could not start"), "{text}");
}

#[tokio::test]
async fn a_follow_up_answer_without_its_text_is_refused_and_starts_no_team() {
    let mut rig = autopilot_rig().await;
    rig.write_rules(&after_merge_follow_up_rules("publish-check", "exit 3"));
    write_fix_pr(&rig);
    rig.start().await;
    std::fs::remove_file(rig.home.rules_dir().join("example").join("fix-pr.md")).unwrap();
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();
    wait_for_after_merge_question(&rig, &lead, 1).await;
    rig.stop().await.unwrap();

    // A `c` answer whose text is missing from the question file: the entry says `follow_up` and has no text.
    let sidecar = rig.home.after_merge_question_file(&lead);
    let mut entries: Vec<serde_json::Value> =
        serde_json::from_str(&std::fs::read_to_string(&sidecar).unwrap()).unwrap();
    entries[0]["state"] = json!("follow_up");
    entries[0].as_object_mut().unwrap().remove("refusal");
    std::fs::write(&sidecar, serde_json::to_string(&entries).unwrap()).unwrap();

    write_fix_pr(&rig);
    rig.start().await;
    rig.wait_for("the refusal of the answer without its text is kept", || {
        std::fs::read_to_string(&sidecar).is_ok_and(|text| text.contains("the text of the answer is missing"))
    })
    .await;
    let state = status_after_restart(&rig).await;
    rig.stop().await.unwrap();
    assert!(
        after_merge_follow_ups(&state, &team).is_empty(),
        "a follow-up answer without its text starts no team"
    );
}

#[tokio::test]
async fn a_restart_with_an_unanswered_refused_follow_up_question_starts_no_team() {
    let mut rig = autopilot_rig().await;
    rig.write_rules(&after_merge_follow_up_rules("publish-check", "exit 3"));
    write_fix_pr(&rig);
    rig.start().await;
    std::fs::remove_file(rig.home.rules_dir().join("example").join("fix-pr.md")).unwrap();
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();
    wait_for_after_merge_question(&rig, &lead, 1).await;
    rig.stop().await.unwrap();

    // The refusal is cleared before the restart, but the human has not answered the question.
    write_fix_pr(&rig);
    rig.start().await;
    wait_for_after_merge_question(&rig, &lead, 1).await;
    let state = status_after_restart(&rig).await;
    rig.stop().await.unwrap();
    assert!(
        after_merge_follow_ups(&state, &team).is_empty(),
        "a restart starts no follow-up the human has not answered"
    );
}

#[tokio::test]
async fn a_restart_after_b_on_a_refused_follow_up_starts_no_team() {
    let mut rig = autopilot_rig().await;
    rig.write_rules(&after_merge_follow_up_rules("publish-check", "exit 3"));
    write_fix_pr(&rig);
    rig.start().await;
    std::fs::remove_file(rig.home.rules_dir().join("example").join("fix-pr.md")).unwrap();
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();
    wait_for_after_merge_question(&rig, &lead, 1).await;
    answer_after_merge(&rig, &lead, 1, "b").await;
    rig.wait_for("the refused follow-up question to be dismissed", || {
        std::fs::read_to_string(rig.home.after_merge_question_file(&lead))
            .is_ok_and(|saved| saved.contains("\"dismissed\""))
    })
    .await;
    rig.stop().await.unwrap();

    // The refusal is cleared before the restart: nothing to do was answered, so no follow-up starts.
    write_fix_pr(&rig);
    rig.start().await;
    let state = status_after_restart(&rig).await;
    rig.stop().await.unwrap();
    assert!(
        after_merge_follow_ups(&state, &team).is_empty(),
        "a restart after b starts no follow-up"
    );
}

#[tokio::test]
async fn a_restart_ignores_a_failed_record_of_another_stage_with_the_same_check_name() {
    let mut rig = autopilot_rig().await;
    // The question of `ask-check` keeps the lead open, so the restart still finds the merged item.
    rig.write_rules(
        "[repo.stages]\nafter_pr_merged = [\
         { name = \"ask-check\", run = [\"sh\", \"-c\", \"exit 3\"], on_fail = \"ask_human\" },\
         { name = \"publish-check\", run = [\"sh\", \"-c\", \"exit 0\"], on_fail = \"follow_up_task\", follow_up = \"fix-pr.md\" }]\n",
    );
    write_fix_pr(&rig);
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();
    wait_for_after_merge_question(&rig, &lead, 1).await;
    stage_records(&rig, &lead, 2).await;
    rig.stop().await.unwrap();

    // A failed record of `before_task_closes` named like the passed after-merge check, at the same commit.
    let path = rig.home.stages_file(&lead);
    let mut records: Vec<serde_json::Value> = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let mut failed = records
        .iter()
        .find(|record| record["check"] == "publish-check")
        .unwrap()
        .clone();
    failed["stage"] = serde_json::json!("before_task_closes");
    failed["outcome"] = serde_json::json!("failed");
    failed["exit_code"] = serde_json::json!(3);
    records.push(failed);
    std::fs::write(&path, serde_json::to_vec(&records).unwrap()).unwrap();

    rig.start().await;
    let state = status_after_restart(&rig).await;
    rig.stop().await.unwrap();
    assert!(
        after_merge_follow_ups(&state, &team).is_empty(),
        "a failed record of another stage starts no after-merge follow-up"
    );
}

/// Rules of two after-merge checks: `first-check` fails with `follow_up_task`, and `second-check` runs `second`.
fn two_follow_up_checks_rules(second: &str) -> String {
    let second = serde_json::to_string(second).unwrap();
    format!(
        "[repo.stages]\nafter_pr_merged = [{{ name = \"first-check\", run = [\"sh\", \"-c\", \"exit 3\"], on_fail = \"follow_up_task\", follow_up = \"fix-pr.md\" }}, {{ name = \"second-check\", run = [\"sh\", \"-c\", {second}] }}]\n"
    )
}

#[tokio::test]
async fn a_refused_follow_up_answer_arriving_after_the_source_rests_is_asked() {
    let mut rig = autopilot_rig().await;
    let flag = rig.repo.join("start-flag");
    let check = serde_json::to_string(&format!("test -e {}", flag.display())).unwrap();
    rig.write_rules(&format!(
        "{}before_task_starts = [{{ name = \"flag\", run = [\"sh\", \"-c\", {check}] }}]\n",
        after_merge_follow_up_rules("publish-check", "exit 3")
    ));
    write_fix_pr(&rig);
    std::fs::write(&flag, "").unwrap();
    rig.start().await;
    let (_team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    std::fs::remove_file(&flag).unwrap();
    let lead = tasks[0].clone();

    let text = wait_for_after_merge_question(&rig, &lead, 1).await;
    rig.stop().await.unwrap();

    assert!(
        text.contains("could not start"),
        "the refusal arrives after the source rests: {text}"
    );
}

#[tokio::test]
async fn a_restart_between_a_failed_follow_up_check_and_a_second_check_starts_its_follow_up() {
    let mut rig = autopilot_rig().await;
    let started = rig.home.root().join("second-started");
    let slow = format!("touch {started:?}; sleep 30");
    rig.write_rules(&two_follow_up_checks_rules(&slow));
    write_fix_pr(&rig);
    rig.start().await;
    let (team, _tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.wait_for("the second after-merge check to start", || started.exists())
        .await;
    rig.stop().await.unwrap();

    rig.write_rules(&two_follow_up_checks_rules("exit 0"));
    rig.start().await;
    let state = rig
        .state_where("the follow-up of the failed first check after the restart", |state| {
            !after_merge_follow_ups(state, &team).is_empty()
        })
        .await;
    rig.stop().await.unwrap();

    assert_eq!(
        after_merge_follow_ups(&state, &team).len(),
        1,
        "the failed first check keeps its follow-up when the second check ends after a restart"
    );
}

#[tokio::test]
async fn a_refused_follow_up_beside_a_question_is_kept_in_the_question() {
    let mut rig = autopilot_rig().await;
    let flag = rig.repo.join("start-flag");
    let check = serde_json::to_string(&format!("test -e {}", flag.display())).unwrap();
    rig.write_rules(&format!(
        "[repo.stages]\nafter_pr_merged = [{{ name = \"ask-check\", run = [\"sh\", \"-c\", \"exit 3\"], on_fail = \"ask_human\" }}, {{ name = \"publish-check\", run = [\"sh\", \"-c\", \"exit 3\"], on_fail = \"follow_up_task\", follow_up = \"fix-pr.md\" }}]\nbefore_task_starts = [{{ name = \"flag\", run = [\"sh\", \"-c\", {check}] }}]\n"
    ));
    write_fix_pr(&rig);
    std::fs::write(&flag, "").unwrap();
    rig.start().await;
    let (_team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    std::fs::remove_file(&flag).unwrap();
    let lead = tasks[0].clone();
    wait_for_after_merge_question(&rig, &lead, 1).await;
    let path = rig.home.after_merge_question_file(&lead);
    rig.wait_for("the refused follow-up to be kept in the question", || {
        std::fs::read_to_string(&path)
            .is_ok_and(|saved| saved.contains("\"ask-check\"") && saved.contains("\"publish-check\""))
    })
    .await;
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn a_refused_follow_up_beside_a_question_keeps_its_refusal_across_a_restart() {
    let mut rig = autopilot_rig().await;
    let flag = rig.repo.join("start-flag");
    let check = serde_json::to_string(&format!("test -e {}", flag.display())).unwrap();
    rig.write_rules(&format!(
        "[repo.stages]\nafter_pr_merged = [{{ name = \"ask-check\", run = [\"sh\", \"-c\", \"exit 3\"], on_fail = \"ask_human\" }}, {{ name = \"publish-check\", run = [\"sh\", \"-c\", \"exit 3\"], on_fail = \"follow_up_task\", follow_up = \"fix-pr.md\" }}]\nbefore_task_starts = [{{ name = \"flag\", run = [\"sh\", \"-c\", {check}] }}]\n"
    ));
    write_fix_pr(&rig);
    std::fs::write(&flag, "").unwrap();
    rig.start().await;
    let (_team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    std::fs::remove_file(&flag).unwrap();
    let lead = tasks[0].clone();
    wait_for_after_merge_question(&rig, &lead, 1).await;
    let path = rig.home.after_merge_question_file(&lead);
    rig.wait_for("the refusal to be kept in the question", || {
        std::fs::read_to_string(&path).is_ok_and(|saved| saved.contains("\"refusal\""))
    })
    .await;
    rig.stop().await.unwrap();

    // The question is still waiting for the human, so the restart keeps it and its refusal in the file.
    rig.start().await;
    rig.stop().await.unwrap();
    let saved = std::fs::read_to_string(&path).unwrap();
    assert!(
        saved.contains("\"refusal\"") && saved.contains("\"publish-check\""),
        "the refusal survives a restart beside the waiting question: {saved}"
    );
}

#[tokio::test]
async fn a_restart_after_the_follow_up_team_is_removed_starts_no_second_one() {
    let mut rig = autopilot_rig().await;
    rig.write_rules(&after_merge_follow_up_rules("publish-check", "exit 3"));
    write_fix_pr(&rig);
    rig.start().await;
    let (team, _tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let state = rig
        .state_where("a follow-up team of the merged pull request", |state| {
            !after_merge_follow_ups(state, &team).is_empty()
        })
        .await;
    let follow = after_merge_follow_ups(&state, &team)[0].clone();
    let reply = crate::client::Connection::connect(&rig.home.socket_file())
        .await
        .unwrap()
        .request(
            agent_core::protocol::Client::Cli,
            agent_core::protocol::Command::Remove(agent_core::protocol::RemoveRequest {
                team: follow,
                force: true,
            }),
        )
        .await
        .unwrap();
    assert!(matches!(reply, Reply::Removed { .. }), "{reply:?}");
    rig.stop().await.unwrap();

    rig.start().await;
    let state = status_after_restart(&rig).await;
    rig.stop().await.unwrap();

    assert!(
        after_merge_follow_ups(&state, &team).is_empty(),
        "a restart after the follow-up team is removed starts no second follow-up"
    );
}

#[tokio::test]
async fn a_follow_up_teams_own_failed_follow_up_check_asks_its_lead() {
    let mut rig = autopilot_rig().await;
    rig.write_rules(&after_merge_follow_up_rules("publish-check", "exit 3"));
    write_fix_pr(&rig);
    rig.start().await;
    let (team, _tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let state = rig
        .state_where("a follow-up team of the merged pull request", |state| {
            !after_merge_follow_ups(state, &team).is_empty()
        })
        .await;
    let follow = after_merge_follow_ups(&state, &team)[0].clone();
    let follow_lead = state
        .team(&follow)
        .unwrap()
        .crew()
        .roster()
        .first()
        .map(|(_, member)| member.task().clone())
        .expect("the follow-up team has a lead");

    let text = wait_for_after_merge_question(&rig, &follow_lead, 1).await;
    let chained = rig
        .state()
        .teams()
        .iter()
        .filter(|t| t.follow_up_of() == Some(&follow))
        .count();
    rig.stop().await.unwrap();

    assert!(
        text.contains("publish-check"),
        "the lead of the follow-up is asked: {text}"
    );
    assert_eq!(chained, 0, "the follow-up team starts no follow-up of its own");
}

#[tokio::test]
async fn removing_the_source_while_its_follow_up_starts_does_not_stop_the_owner() {
    let mut rig = autopilot_rig().await;
    let flag = rig.repo.join("start-flag");
    let started = rig.home.root().join("start-check-started");
    let done = rig.home.root().join("refusal-done");
    let check = serde_json::to_string(&format!(
        "test -e {flag} || {{ touch {started}; sleep 3; touch {done}; exit 3; }}",
        flag = flag.display(),
        started = started.display(),
        done = done.display()
    ))
    .unwrap();
    rig.write_rules(&format!(
        "{}before_task_starts = [{{ name = \"flag\", run = [\"sh\", \"-c\", {check}] }}]\n",
        after_merge_follow_up_rules("publish-check", "exit 3")
    ));
    write_fix_pr(&rig);
    std::fs::write(&flag, "").unwrap();
    rig.start().await;
    let (team, _tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    std::fs::remove_file(&flag).unwrap();
    rig.wait_for("the follow-up start check to run", || started.exists())
        .await;

    let reply = crate::client::Connection::connect(&rig.home.socket_file())
        .await
        .unwrap()
        .request(
            agent_core::protocol::Client::Cli,
            agent_core::protocol::Command::Remove(agent_core::protocol::RemoveRequest {
                team: team.clone(),
                force: true,
            }),
        )
        .await
        .unwrap();
    assert!(matches!(reply, Reply::Removed { .. }), "{reply:?}");
    // The owner has handled the refusal once it logs that the removed source has no lead to tell: only then does the
    // stop follow the completion, so the test fails when that completion ends the owner.
    rig.wait_for("the refused follow-up start to end", || done.exists())
        .await;
    wait_for_log(&rig, LogEvent::GateCannotStart, "has no lead to tell").await;

    rig.stop()
        .await
        .expect("the owner goes on after the source team is removed while its follow-up starts");
}

#[tokio::test]
async fn the_owner_logs_a_refused_start_of_a_removed_source_before_it_goes_on() {
    let mut rig = autopilot_rig().await;
    let flag = rig.repo.join("start-flag");
    let started = rig.home.root().join("start-check-started");
    let done = rig.home.root().join("refusal-done");
    let check = serde_json::to_string(&format!(
        "test -e {flag} || {{ touch {started}; sleep 3; touch {done}; exit 3; }}",
        flag = flag.display(),
        started = started.display(),
        done = done.display()
    ))
    .unwrap();
    rig.write_rules(&format!(
        "{}before_task_starts = [{{ name = \"flag\", run = [\"sh\", \"-c\", {check}] }}]\n",
        after_merge_follow_up_rules("publish-check", "exit 3")
    ));
    write_fix_pr(&rig);
    std::fs::write(&flag, "").unwrap();
    rig.start_with_log_layer(log_layer(&rig)).await;
    let (team, _tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    std::fs::remove_file(&flag).unwrap();
    rig.wait_for("the follow-up start check to run", || started.exists())
        .await;

    let reply = crate::client::Connection::connect(&rig.home.socket_file())
        .await
        .unwrap()
        .request(
            agent_core::protocol::Client::Cli,
            agent_core::protocol::Command::Remove(agent_core::protocol::RemoveRequest {
                team: team.clone(),
                force: true,
            }),
        )
        .await
        .unwrap();
    assert!(matches!(reply, Reply::Removed { .. }), "{reply:?}");
    rig.wait_for("the refused follow-up start to end", || done.exists())
        .await;

    // The owner has handled the refusal once it logs that the removed team has no lead to tell: only then is the
    // daemon stopped, so the refusal is not cut before the owner takes it.
    wait_for_log(
        &rig,
        agent_core::log::LogEvent::GateCannotStart,
        "an after-merge follow-up has no lead to tell",
    )
    .await;
    rig.stop()
        .await
        .expect("the owner goes on after the refusal of a removed source team");
}

#[tokio::test]
async fn an_answer_to_an_asked_question_tells_the_kept_refusal() {
    const REFUSAL: &str = "The follow-up task could not start: the start was refused for the test.";
    let mut rig = autopilot_rig().await;
    rig.write_rules(&after_merge_ask_rules("publish-check", "exit 3"));
    rig.start().await;
    let (_team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();
    wait_for_after_merge_question(&rig, &lead, 1).await;
    rig.stop().await.unwrap();

    // A refused follow-up start is kept beside the asked question; the human answers `b` while the daemon is stopped.
    let sidecar = rig.home.after_merge_question_file(&lead);
    let mut entries: Vec<serde_json::Value> =
        serde_json::from_str(&std::fs::read_to_string(&sidecar).unwrap()).unwrap();
    entries[0]["refusal"] = json!(REFUSAL);
    std::fs::write(&sidecar, serde_json::to_string(&entries).unwrap()).unwrap();
    let path = rig.home.questions_file(&lead, NonZeroU32::MIN);
    let file = agent_core::questions::QuestionsFile::parse(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let answers = AnswerList::try_from(vec![AnswerInput {
        question: NonZeroU32::MIN,
        verdict: Verdict::from_text("b").unwrap().unwrap(),
    }])
    .unwrap();
    let answered = crate::daemon::questions::apply(&file, &answers).unwrap();
    std::fs::write(&path, answered.render()).unwrap();

    let mut stepped = stepped(&rig).await;
    let (notices, mut deliveries) = mpsc::channel(64);
    stepped.owner.parts.notices = notices;
    stepped.owner.recover().await.unwrap();
    stepped.owner.adopt_open_questions().await.unwrap();
    drop(stepped.owner);
    let mut notes = Vec::new();
    while let Ok(delivery) = deliveries.try_recv() {
        notes.push(format!(
            "{}\n{}",
            delivery.notification.title(),
            delivery.notification.body()
        ));
    }
    crate::daemon::history::close(stepped.writer).await;

    assert!(
        notes.iter().any(|note| note.contains(REFUSAL)),
        "the answer to the asked question tells the human the kept refusal: {notes:?}"
    );
}

/// #1105: the worktree of a finished team is removed on purpose. The after-merge check a restart runs for it falls back
/// to the repository checkout; the missing worktree is no git boundary refusal and leaves the lead as it was.
#[tokio::test]
async fn a_restart_check_whose_lead_worktree_was_removed_does_not_fail_the_lead() {
    let mut rig = autopilot_rig().await;
    let lead = stop_while_after_merge_check_runs(&mut rig, "removed-worktree-started").await;
    let before = rig.state().find_task(&lead).expect("the lead").member.status();
    assert_ne!(before, TaskStatus::Failed);
    let repo = rig.state().find_task(&lead).expect("the lead").team.repo().clone();
    let worktree = rig.home.worktree_dir(&repo, &lead);
    if worktree.exists() {
        std::fs::remove_dir_all(&worktree).unwrap();
    }

    rig.write_rules(&stage_rules(&[("slow", "exit 0")]));
    rig.start().await;
    let records = stage_records(&rig, &lead, 1).await;
    rig.stop().await.unwrap();

    assert_eq!(records[0].outcome, StageCheckOutcome::Passed);
    let refusals: Vec<_> = Reader::open(&rig.home.history_file())
        .unwrap()
        .daemon_logs()
        .unwrap()
        .into_iter()
        .filter(|row| row.event() == LogEvent::GitBoundaryRefused)
        .collect();
    assert!(
        refusals.is_empty(),
        "a removed worktree is no boundary refusal: {refusals:?}"
    );
    assert_eq!(rig.state().find_task(&lead).expect("the lead").member.status(), before);
}

#[tokio::test]
async fn after_merge_checks_recover_from_a_squash_receipt_without_history() {
    let mut rig = autopilot_rig().await;
    let lead = stop_while_after_merge_check_runs(&mut rig, "squash-started").await;
    let squash = add_ordinary_commit(&rig, "Squashed work (#1)");
    let state_path = rig.home.state_file();
    let mut state: serde_json::Value = serde_json::from_slice(&std::fs::read(&state_path).unwrap()).unwrap();
    let team = &mut state["teams"][0];
    let completion = team["items"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .map(|item| &mut item["phase"]["completion"])
        .find(|completion| completion["how"] == "merged")
        .expect("a merged item");
    assert!(completion["merged_head"].is_string(), "{completion}");
    completion["merge_commit"] = json!(squash);
    for round in team["rounds"].as_array_mut().unwrap() {
        if round
            .get("merge_receipt")
            .is_some_and(|receipt| receipt["pr"]["number"] == 1)
        {
            round["merge_receipt"]["commit"] = json!(squash);
        }
    }
    std::fs::write(&state_path, serde_json::to_vec(&state).unwrap()).unwrap();
    remove_history(&rig);
    let head = rig.home.root().join("squash-head");
    let script = format!("git rev-parse HEAD > {}; exit 0", head.display());
    rig.write_rules(&after_merge_rules("head", &script));
    rig.start_with_log_layer(log_layer(&rig)).await;
    let records_path = rig.home.stages_file(&lead);
    let read_records = || {
        std::fs::read(&records_path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Vec<StageCheckRecord>>(&bytes).ok())
            .unwrap_or_default()
    };
    let skipped = || {
        Reader::open(&rig.home.history_file())
            .and_then(|reader| reader.daemon_logs())
            .is_ok_and(|rows| {
                rows.iter().any(|row| {
                    row.event() == LogEvent::GitCallFailed
                        && row.message().contains("no unambiguous merge commit is known")
                })
            })
    };
    rig.wait_for("the squash receipt recovery or a skip log", || {
        !read_records().is_empty() || skipped()
    })
    .await;
    let records = read_records();
    rig.stop().await.unwrap();

    assert_eq!(
        records.len(),
        1,
        "a squash receipt must recover the after-merge check without history"
    );
    assert_eq!(records[0].commit.as_str(), squash);
    assert_eq!(records[0].outcome, StageCheckOutcome::Passed);
    assert_eq!(std::fs::read_to_string(&head).unwrap().trim(), squash);
}

#[tokio::test]
async fn after_merge_checks_recover_from_a_fast_forward_receipt_without_history() {
    let mut rig = autopilot_rig().await;
    let lead = stop_while_after_merge_check_runs(&mut rig, "fast-forward-started").await;
    let state_path = rig.home.state_file();
    let state: serde_json::Value = serde_json::from_slice(&std::fs::read(&state_path).unwrap()).unwrap();
    let completion = state["teams"][0]["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| &item["phase"]["completion"])
        .find(|completion| completion["how"] == "merged")
        .expect("a merged item");
    let merged = completion["merged_head"].as_str().expect("a merged head").to_owned();
    assert_eq!(completion["merge_commit"], json!(merged), "{completion}");
    remove_history(&rig);
    let head = rig.home.root().join("fast-forward-head");
    let script = format!("git rev-parse HEAD > {}; exit 0", head.display());
    rig.write_rules(&after_merge_rules("head", &script));
    rig.start_with_log_layer(log_layer(&rig)).await;
    let records_path = rig.home.stages_file(&lead);
    let read_records = || {
        std::fs::read(&records_path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Vec<StageCheckRecord>>(&bytes).ok())
            .unwrap_or_default()
    };
    let skipped = || {
        Reader::open(&rig.home.history_file())
            .and_then(|reader| reader.daemon_logs())
            .is_ok_and(|rows| {
                rows.iter().any(|row| {
                    row.event() == LogEvent::GitCallFailed
                        && row.message().contains("no unambiguous merge commit is known")
                })
            })
    };
    rig.wait_for("the fast-forward receipt recovery or a skip log", || {
        !read_records().is_empty() || skipped()
    })
    .await;
    let records = read_records();
    rig.stop().await.unwrap();

    assert_eq!(
        records.len(),
        1,
        "a fast-forward receipt must recover the after-merge check without history"
    );
    assert_eq!(records[0].commit.as_str(), merged);
    assert_eq!(records[0].outcome, StageCheckOutcome::Passed);
    assert_eq!(std::fs::read_to_string(&head).unwrap().trim(), merged);
}
