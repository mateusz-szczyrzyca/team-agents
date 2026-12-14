//! A questions file that a run marked `**ANSWERED**` when it ends `STATUS: QUESTIONS` is not adopted: the copy under the
//! records still waits for the human and the notice names it; a file without the marker writes the same notice.

use std::num::NonZeroU32;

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

// The name predates the rule: the run's own answer is not adopted. The question waits and the human is told where to answer.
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
    let notice = rig.notification_with(WAITING_FOR_ANSWERS).await;
    rig.wait_for("the run's own answer to be logged", || {
        Reader::open(&rig.home.history_file())
            .and_then(|reader| reader.daemon_logs())
            .is_ok_and(|logs| logs.iter().any(|row| row.event() == LogEvent::QuestionsSelfAnswered))
    })
    .await;
    rig.status_is(&tasks[0], TaskStatus::Questions).await;
    rig.stop().await.unwrap();

    let copy_path = rig.home.questions_file(&tasks[0], NonZeroU32::MIN);
    assert!(
        notice.contains(&copy_path.display().to_string()),
        "the notice must name the records copy, got: {notice}"
    );
    assert_eq!(rig.runs(&tasks[0]), 1, "the run's own answer woke the lead again");
    let copy = std::fs::read_to_string(&copy_path).unwrap();
    assert!(
        !copy
            .lines()
            .any(|line| line.trim() == "**ANSWERED**" || line.trim_end() == "**Verdict:** a"),
        "the run's answer leaked into the records copy: {copy}"
    );

    let reader = Reader::open(&rig.home.history_file()).unwrap();
    let logs = reader.daemon_logs().unwrap();
    assert!(
        !logs.iter().any(|row| row.event() == LogEvent::QuestionsAnswered),
        "the run's own answer must not be logged as an answer, got: {logs:?}"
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
    assert!(questions[0].is_open(), "the run's answer closed the question");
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
