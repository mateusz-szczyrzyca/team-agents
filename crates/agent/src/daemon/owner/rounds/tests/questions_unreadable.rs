//! An unreadable questions file written by a member that keeps a plan sends the run back with the parse error and file
//! path while below `[plan] bounces`, without writing a notification; when rewritten validly, the questions are
//! recorded and the human is notified. With `[plan] bounces = 0` or once the limit is reached, the task fails as before.

use std::num::NonZeroU32;

use agent_core::log::LogEvent;
use agent_core::state::MergeMode;
use agent_core::status::TaskStatus;
use agent_runtime::history::Reader;

use super::rig::{ONE, Rig, investigator, normal};

/// Reviewers that never give a verdict: they end their turn and wait.
const SILENT: &str = "sleep";

/// The text of a questions notification that tells the human the task waits for answers.
const WAITING_FOR_ANSWERS: &str = "waiting for answers";

/// Enables plan send-backs on `rig` with `bounces` allowed send-backs.
fn set_bounces(rig: &Rig, bounces: u32) {
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    std::fs::write(
        rig.home.config_file(),
        config.replace("[plan]\nbounces = 0\n", &format!("[plan]\nbounces = {bounces}\n")),
    )
    .unwrap();
}

#[tokio::test]
async fn unreadable_questions_file_sends_run_back_with_parse_error_then_records_valid_questions() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "ask-bad-heading,ask-here"),
            investigator("inv-r1", SILENT),
            investigator("inv-r2", SILENT),
        ],
        5,
        false,
    )
    .await;
    set_bounces(&rig, 3);
    rig.start().await;

    let (_team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.wait_for("the task settles on Questions or Failed", || {
        matches!(
            rig.state().find_task(&tasks[0]).map(|found| found.member.status()),
            Some(TaskStatus::Questions | TaskStatus::Failed)
        )
    })
    .await;
    assert_eq!(
        rig.state().find_task(&tasks[0]).unwrap().member.status(),
        TaskStatus::Questions,
        "unreadable questions file must send the run back rather than fail"
    );
    let notice = rig.notification_with(WAITING_FOR_ANSWERS).await;
    rig.wait_for("the task ran twice to rewrite its questions file", || {
        rig.runs(&tasks[0]) >= 2
    })
    .await;
    let second_prompt = rig.prompt(&tasks[0], 2).await;
    rig.stop().await.unwrap();

    let expected_file = rig
        .home
        .run_questions_file(&tasks[0], NonZeroU32::new(1).unwrap())
        .display()
        .to_string();
    assert!(
        second_prompt.contains(&expected_file),
        "second run prompt must name the questions file {expected_file}, got:\n{second_prompt}"
    );
    assert!(
        second_prompt.contains("the file has no questions in the \"## N. title\" format"),
        "second run prompt must carry the parse error, got:\n{second_prompt}"
    );

    let notifications = rig.notifications();
    assert_eq!(
        notifications.len(),
        1,
        "expected only the waiting-for-answers notice and none for the send-back, got: {notifications:?}"
    );
    assert!(notice.contains("Status: ❓ waiting for answers"), "{notice}");

    let reader = Reader::open(&rig.home.history_file()).unwrap();
    let logs = reader.daemon_logs().unwrap();
    assert!(
        logs.iter().any(|row| row.event() == LogEvent::QuestionsFileInvalid),
        "expected a questions_file_invalid log row, got: {logs:?}"
    );

    let state = rig.state();
    let member = state.find_task(&tasks[0]).unwrap().member;
    assert_eq!(member.questions().len(), 1);
    assert!(member.questions()[0].is_open());
    assert_eq!(member.plan().unwrap().sent_back(), 1);
}

#[tokio::test]
async fn unreadable_questions_file_fails_when_plan_bounces_is_zero() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "ask-bad-heading"),
            investigator("inv-r1", SILENT),
            investigator("inv-r2", SILENT),
        ],
        5,
        false,
    )
    .await;
    rig.start().await;

    let (_team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.status_is(&tasks[0], TaskStatus::Failed).await;
    let notice = rig.notification_with("questions-1.md").await;
    rig.stop().await.unwrap();

    assert_eq!(rig.runs(&tasks[0]), 1);
    assert!(notice.contains("questions-1.md"), "{notice}");

    let reader = Reader::open(&rig.home.history_file()).unwrap();
    let logs = reader.daemon_logs().unwrap();
    assert!(
        logs.iter().any(|row| row.event() == LogEvent::QuestionsFileInvalid),
        "expected a questions_file_invalid log row, got: {logs:?}"
    );
}

#[tokio::test]
async fn unreadable_questions_file_fails_once_bounce_limit_is_reached() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "ask-bad-heading,ask-bad-heading"),
            investigator("inv-r1", SILENT),
            investigator("inv-r2", SILENT),
        ],
        5,
        false,
    )
    .await;
    set_bounces(&rig, 1);
    rig.start().await;

    let (_team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.status_is(&tasks[0], TaskStatus::Failed).await;
    let notice = rig.notification_with("questions-1.md").await;
    rig.stop().await.unwrap();

    assert_eq!(rig.runs(&tasks[0]), 2);
    assert!(notice.contains("questions-1.md"), "{notice}");

    let state = rig.state();
    let member = state.find_task(&tasks[0]).unwrap().member;
    assert_eq!(member.plan().unwrap().sent_back(), 1);
}

/// Mutates the serialized JSON object of `task` in `state.json`.
fn edit_member_json(
    rig: &Rig,
    task: &agent_core::ids::TaskId,
    edit: impl FnOnce(&mut serde_json::Map<String, serde_json::Value>),
) {
    let state_path = rig.home.state_file();
    let raw = std::fs::read_to_string(&state_path).unwrap();
    let mut doc: serde_json::Value = serde_json::from_str(&raw).unwrap();
    let task_id = task.as_str();
    let mut edit = Some(edit);
    for team in doc["teams"].as_array_mut().unwrap() {
        let crew = team["crew"].as_object_mut().unwrap();
        for key in ["member", "coordinator"] {
            if let Some(member) = crew.get_mut(key).and_then(serde_json::Value::as_object_mut)
                && member.get("task").and_then(serde_json::Value::as_str) == Some(task_id)
                && let Some(apply) = edit.take()
            {
                apply(member);
            }
        }
        if let Some(members) = crew.get_mut("members").and_then(serde_json::Value::as_array_mut) {
            for member in members.iter_mut().filter_map(serde_json::Value::as_object_mut) {
                if member.get("task").and_then(serde_json::Value::as_str) == Some(task_id)
                    && let Some(apply) = edit.take()
                {
                    apply(member);
                }
            }
        }
    }
    assert!(edit.is_none(), "expected to find task {task_id} in state.json");
    std::fs::write(&state_path, serde_json::to_string_pretty(&doc).unwrap()).unwrap();
}

#[tokio::test]
async fn unreadable_questions_file_honours_human_granted_send_backs() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "sleep,ask-bad-heading,ask-here"),
            investigator("inv-r1", SILENT),
            investigator("inv-r2", SILENT),
        ],
        5,
        false,
    )
    .await;
    rig.start().await;

    let (_team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.status_is(&tasks[0], TaskStatus::Waiting).await;
    rig.stop().await.unwrap();

    edit_member_json(&rig, &tasks[0], |member| {
        member["plan"]["granted"] = serde_json::json!(1);
    });
    assert_eq!(
        rig.state()
            .find_task(&tasks[0])
            .unwrap()
            .member
            .plan()
            .unwrap()
            .granted(),
        1
    );

    rig.start().await;
    rig.resume(&tasks[0]).await;
    rig.wait_for("the task settles on Questions or Failed after granted retry", || {
        matches!(
            rig.state().find_task(&tasks[0]).map(|found| found.member.status()),
            Some(TaskStatus::Questions | TaskStatus::Failed)
        )
    })
    .await;
    assert_eq!(
        rig.state().find_task(&tasks[0]).unwrap().member.status(),
        TaskStatus::Questions,
        "a human-granted send-back must allow rewriting an unreadable questions file even when bounces = 0"
    );
    let notice = rig.notification_with(WAITING_FOR_ANSWERS).await;
    rig.wait_for(
        "the task ran three times (sleep, bad questions, valid questions)",
        || rig.runs(&tasks[0]) >= 3,
    )
    .await;
    let third_prompt = rig.prompt(&tasks[0], 3).await;
    rig.stop().await.unwrap();

    let expected_file = rig
        .home
        .run_questions_file(&tasks[0], NonZeroU32::new(1).unwrap())
        .display()
        .to_string();
    assert!(
        third_prompt.contains(&expected_file),
        "third run prompt must name the questions file {expected_file}, got:\n{third_prompt}"
    );
    assert!(
        third_prompt.contains("the file has no questions in the \"## N. title\" format"),
        "third run prompt must carry the parse error, got:\n{third_prompt}"
    );
    let notifications = rig.notifications();
    assert_eq!(
        notifications.len(),
        1,
        "expected only the waiting-for-answers notice and none for the granted send-back, got: {notifications:?}"
    );
    assert!(notice.contains("Status: ❓ waiting for answers"), "{notice}");

    let state = rig.state();
    let keeping = state.find_task(&tasks[0]).unwrap().member.plan().unwrap();
    assert_eq!(keeping.sent_back(), 1);
    assert_eq!(keeping.granted(), 1);
}

#[tokio::test]
async fn unreadable_questions_file_fails_when_plan_send_backs_already_exhausted_budget() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "done,ask-bad-heading,ask-here"),
            investigator("inv-r1", SILENT),
            investigator("inv-r2", SILENT),
        ],
        5,
        false,
    )
    .await;
    set_bounces(&rig, 1);
    rig.start().await;

    let (_team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.wait_for("the task settles on Questions or Failed after shared budget", || {
        matches!(
            rig.state().find_task(&tasks[0]).map(|found| found.member.status()),
            Some(TaskStatus::Questions | TaskStatus::Failed)
        )
    })
    .await;
    assert_eq!(
        rig.state().find_task(&tasks[0]).unwrap().member.status(),
        TaskStatus::Failed,
        "an already-consumed plan bounce must leave no budget for an unreadable questions file"
    );
    let notice = rig.notification_with("questions-1.md").await;
    rig.stop().await.unwrap();

    assert_eq!(rig.runs(&tasks[0]), 2);
    assert!(notice.contains("questions-1.md"), "{notice}");

    let reader = Reader::open(&rig.home.history_file()).unwrap();
    let logs = reader.daemon_logs().unwrap();
    assert!(
        logs.iter().any(|row| row.event() == LogEvent::QuestionsFileInvalid),
        "expected a questions_file_invalid log row, got: {logs:?}"
    );

    let state = rig.state();
    let member = state.find_task(&tasks[0]).unwrap().member;
    assert_eq!(member.plan().unwrap().sent_back(), 1);
}

#[tokio::test]
async fn unreadable_questions_file_fails_for_member_without_plan() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "sleep,ask-bad-heading,ask-here"),
            investigator("inv-r1", SILENT),
            investigator("inv-r2", SILENT),
        ],
        5,
        false,
    )
    .await;
    set_bounces(&rig, 3);
    rig.start().await;

    let (_team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.status_is(&tasks[0], TaskStatus::Waiting).await;
    rig.stop().await.unwrap();

    edit_member_json(&rig, &tasks[0], |member| {
        member.remove("plan");
    });
    assert!(rig.state().find_task(&tasks[0]).unwrap().member.plan().is_none());

    rig.start().await;
    rig.resume(&tasks[0]).await;
    rig.wait_for("the no-plan task settles on Questions or Failed", || {
        matches!(
            rig.state().find_task(&tasks[0]).map(|found| found.member.status()),
            Some(TaskStatus::Questions | TaskStatus::Failed)
        )
    })
    .await;
    assert_eq!(
        rig.state().find_task(&tasks[0]).unwrap().member.status(),
        TaskStatus::Failed,
        "a member without a plan must fail immediately on an unreadable questions file"
    );
    let notice = rig.notification_with("questions-1.md").await;
    rig.stop().await.unwrap();

    assert_eq!(rig.runs(&tasks[0]), 2);
    assert!(notice.contains("questions-1.md"), "{notice}");

    let reader = Reader::open(&rig.home.history_file()).unwrap();
    let logs = reader.daemon_logs().unwrap();
    assert!(
        logs.iter().any(|row| row.event() == LogEvent::QuestionsFileInvalid),
        "expected a questions_file_invalid log row, got: {logs:?}"
    );
    assert!(rig.state().find_task(&tasks[0]).unwrap().member.plan().is_none());
}
