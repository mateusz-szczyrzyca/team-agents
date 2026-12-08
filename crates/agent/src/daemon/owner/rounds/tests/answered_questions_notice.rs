//! A questions file already carrying `**ANSWERED**` when a run ends `STATUS: QUESTIONS` is recorded and adopted
//! without writing a "waiting for answers" notification; the same file without `**ANSWERED**` still writes one.

use agent_core::history::{HistoryEvent, Record};
use agent_core::log::LogEvent;
use agent_core::state::MergeMode;
use agent_core::status::TaskStatus;
use agent_runtime::history::Reader;

use super::rig::{ONE, Rig, investigator, normal};

/// Reviewers that never give a verdict: they end their turn and wait.
const SILENT: &str = "sleep";

/// The text of a questions notification that tells the human the task waits for answers.
const WAITING_FOR_ANSWERS: &str = "waiting for answers";

#[tokio::test]
async fn already_answered_questions_file_resumes_the_task_without_waiting_for_answers_notice() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "ask-answered,work"),
            investigator("inv-r1", SILENT),
            investigator("inv-r2", SILENT),
        ],
        5,
        false,
    )
    .await;
    rig.start().await;

    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.wait_for("the task runs again after adopting the saved answer", || {
        rig.runs(&tasks[0]) >= 2
    })
    .await;
    rig.stop().await.unwrap();

    let notifications = rig.notifications();
    assert!(
        notifications.iter().all(|text| !text.contains(WAITING_FOR_ANSWERS)),
        "expected no 'waiting for answers' notification, got: {notifications:?}"
    );

    let reader = Reader::open(&rig.home.history_file()).unwrap();
    let logs = reader.daemon_logs().unwrap();
    assert!(
        logs.iter().any(|row| row.event() == LogEvent::QuestionsAnswered),
        "expected a questions_answered log row, got: {logs:?}"
    );
    let asked_count = reader
        .team_records(&team)
        .unwrap()
        .into_iter()
        .filter(|stored| {
            matches!(
                &stored.record,
                Record::Event(event) if matches!(
                    &event.event,
                    HistoryEvent::QuestionAsked { task, .. } if task == &tasks[0]
                )
            )
        })
        .count();
    assert_eq!(asked_count, 1, "QuestionAsked history record must still be written");

    let state = rig.state();
    let questions = state.find_task(&tasks[0]).unwrap().member.questions();
    assert_eq!(questions.len(), 1);
    assert!(!questions[0].is_open());
}

#[tokio::test]
async fn unanswered_questions_file_still_writes_waiting_for_answers_notice() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "ask-here"),
            investigator("inv-r1", SILENT),
            investigator("inv-r2", SILENT),
        ],
        5,
        false,
    )
    .await;
    rig.start().await;

    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let notice = rig.notification_with(WAITING_FOR_ANSWERS).await;
    rig.status_is(&tasks[0], TaskStatus::Questions).await;
    rig.stop().await.unwrap();

    assert!(notice.contains("Status: ❓ waiting for answers"), "{notice}");

    let reader = Reader::open(&rig.home.history_file()).unwrap();
    let asked_count = reader
        .team_records(&team)
        .unwrap()
        .into_iter()
        .filter(|stored| {
            matches!(
                &stored.record,
                Record::Event(event) if matches!(
                    &event.event,
                    HistoryEvent::QuestionAsked { task, .. } if task == &tasks[0]
                )
            )
        })
        .count();
    assert_eq!(asked_count, 1, "QuestionAsked history record must be written");

    let state = rig.state();
    let questions = state.find_task(&tasks[0]).unwrap().member.questions();
    assert_eq!(questions.len(), 1);
    assert!(questions[0].is_open());
}
