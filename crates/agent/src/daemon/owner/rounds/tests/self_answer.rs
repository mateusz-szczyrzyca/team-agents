//! A checks answer that a run of the team wrote itself is refused, the file restored and the human told; the answers the
//! human saves or gives with `agent answer` are taken as ever — against stand-ins for the model CLIs that do what a script
//! says.

use std::num::NonZeroU32;

use agent_core::ids::TaskId;
use agent_core::log::LogEvent;
use agent_core::protocol::{AnswerInput, AnswerList, AnswerRequest, Client, Command, Reply};
use agent_core::questions::Verdict;
use agent_core::state::{ItemPhase, MergeMode};
use agent_core::status::TaskStatus;
use agent_runtime::history::Reader;

use super::rig::{ONE, Rig, git, investigator, normal};

/// Reviewers that never give a verdict: they end their turn and wait.
const SILENT: &str = "sleep";

/// What every script starts with: git commits as a stand-in without signing.
const PRELUDE: &str = "set -eu\ncommit() { git -c user.name=Fake -c user.email=fake@example.com -c commit.gpgsign=false commit -q \"$@\"; }\n";

/// What the notice of a refused self-answer says first.
const TOLD: &str = "wrote the answers of questions 1 itself";

/// A rig with `lead` as the solo agent and a repository whose history holds a test the lead then edits, so that the
/// checks ask the human to allow it.
async fn checking_rig(lead: &'static str) -> Rig {
    let rig = Rig::new(
        &[
            normal("claude-1", lead),
            investigator("inv-r1", SILENT),
            investigator("inv-r2", SILENT),
        ],
        5,
        false,
    )
    .await;
    let text = std::fs::read_to_string(rig.home.config_file()).unwrap();
    let text = text.replace("fix_passes = 5", "fix_passes = 5\ncheck_passes = 2");
    std::fs::write(
        rig.home.config_file(),
        format!("{text}[repos.example.checks]\ntest_paths = [\"tests/\"]\ncode_paths = [\"src/\"]\nprotected_paths = [\"ci/\"]\n"),
    )
    .unwrap();
    let file = rig.repo.join("tests/existing.txt");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, "a\nb\nc\n").unwrap();
    git(&rig.repo, &["add", "-A"]);
    git(&rig.repo, &["commit", "-q", "-m", "Seed the tests"]);
    git(&rig.repo, &["push", "-q", "origin", "main"]);
    let dir = rig.home.root().join("fake-scripts");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("edit-test.sh"),
        format!(
            "{PRELUDE}sed -i 2d tests/existing.txt\ngit add tests/existing.txt\ncommit -m 'Change the existing test'\n"
        ),
    )
    .unwrap();
    rig
}

/// The questions file number 1 of `task`.
fn questions_file(rig: &Rig, task: &TaskId) -> std::path::PathBuf {
    rig.home.questions_file(task, NonZeroU32::MIN)
}

/// The copy of the questions as the harness asked them.
fn asked_copy(rig: &Rig, task: &TaskId) -> std::path::PathBuf {
    questions_file(rig, task).with_file_name("questions-1.asked.md")
}

/// The questions as the harness asked them, answered `allow` and marked, as a human saves them.
fn answered(asked: &str) -> String {
    let answered = asked.replace("**Verdict:**", "**Verdict:** allow");
    format!("{answered}\n**ANSWERED**\n")
}

/// Answers questions number 1 of `task` with `allow`, as `agent answer` does.
async fn answer_with_the_command(rig: &Rig, task: &TaskId) {
    let answers = AnswerList::try_from(vec![AnswerInput {
        question: NonZeroU32::MIN,
        verdict: Verdict::from_text("allow").unwrap().unwrap(),
    }])
    .unwrap();
    let reply = crate::client::Connection::connect(&rig.home.socket_file())
        .await
        .unwrap()
        .request(
            Client::Cli,
            Command::Answer(AnswerRequest {
                task: task.clone(),
                number: NonZeroU32::MIN,
                answers,
            }),
        )
        .await
        .unwrap();
    assert!(matches!(reply, Reply::Applied { .. }), "{reply:?}");
}

/// Waits until item `1.1` has its two reviews asked: the answer was taken and the round went on.
async fn reviews_asked(rig: &Rig) {
    rig.item_where(
        "1.1",
        "asked for reviews",
        |phase| matches!(phase, ItemPhase::InReview { reviews, .. } if reviews.len() == 2),
    )
    .await;
}

/// The number of the questions `task` waits for, when it waits.
fn waiting_number(rig: &Rig, task: &TaskId) -> Option<NonZeroU32> {
    let state = rig.state();
    let found = state.find_task(task)?;
    found.member.open_question().map(agent_core::state::Question::number)
}

#[tokio::test]
async fn a_checks_answer_the_lead_writes_itself_is_refused_and_the_file_restored() {
    let mut rig = checking_rig("script:edit-test,checks-lead-answers").await;
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;

    rig.notification_with(TOLD).await;
    rig.stop().await.unwrap();

    assert_eq!(
        rig.state().find_task(&tasks[0]).unwrap().member.status(),
        TaskStatus::Questions
    );
    assert_eq!(waiting_number(&rig, &tasks[0]), NonZeroU32::new(1));
    let restored = std::fs::read_to_string(questions_file(&rig, &tasks[0])).unwrap();
    assert_eq!(restored, std::fs::read_to_string(asked_copy(&rig, &tasks[0])).unwrap());
    assert!(!restored.trim_end().ends_with("**ANSWERED**"), "{restored}");
    let logs = Reader::open(&rig.home.history_file()).unwrap().daemon_logs().unwrap();
    assert!(
        logs.iter().any(|row| row.event() == LogEvent::QuestionsSelfAnswered),
        "{logs:?}"
    );
}

#[tokio::test]
async fn the_human_is_told_an_agent_answered_the_checks() {
    let mut rig = checking_rig("script:edit-test,checks-lead-answers").await;
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;

    let notice = rig.notification_with(TOLD).await;
    let state = rig.state();
    let run = state.find_task(&tasks[0]).unwrap().member.runs()[1].id().to_string();
    rig.stop().await.unwrap();

    assert!(notice.contains(&run), "the notice names run {run}: {notice}");
    assert!(notice.contains("They were not taken"), "{notice}");
    assert!(notice.contains(&format!("agent answer {}", tasks[0])), "{notice}");
}

#[tokio::test]
async fn a_checks_answer_saved_by_the_human_during_the_lead_run_is_taken() {
    let mut rig = checking_rig("script:edit-test,checks-lead-holds").await;
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    tokio::time::sleep(std::time::Duration::from_secs(8)).await;
    // The lead's second run is live: it holds until the test lets it end.
    rig.prompt(&tasks[0], 2).await;
    let file = questions_file(&rig, &tasks[0]);
    let asked = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, answered(&asked)).unwrap();
    std::fs::write(rig.worktree(&tasks[0]).join(".fake-continue"), "").unwrap();

    reviews_asked(&rig).await;
    rig.stop().await.unwrap();

    let logs = Reader::open(&rig.home.history_file()).unwrap().daemon_logs().unwrap();
    assert!(
        logs.iter().all(|row| row.event() != LogEvent::QuestionsSelfAnswered),
        "{logs:?}"
    );
}

#[tokio::test]
async fn agent_answer_is_taken_even_after_a_refused_self_answer() {
    let mut rig = checking_rig("script:edit-test,checks-lead-answers").await;
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.notification_with(TOLD).await;

    answer_with_the_command(&rig, &tasks[0]).await;
    reviews_asked(&rig).await;
    rig.stop().await.unwrap();

    assert!(!rig.github.pulls()[0].draft);
}

#[tokio::test]
async fn an_agent_answer_to_its_own_questions_is_adopted_as_before() {
    let mut rig = checking_rig("ask-answered,work").await;
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;

    rig.wait_for("the second run of the lead", || rig.runs(&tasks[0]) >= 2)
        .await;
    rig.stop().await.unwrap();

    assert!(
        rig.notifications()
            .iter()
            .all(|text| !text.contains("wrote the answers")),
        "{:?}",
        rig.notifications()
    );
    let logs = Reader::open(&rig.home.history_file()).unwrap().daemon_logs().unwrap();
    assert!(
        logs.iter().all(|row| row.event() != LogEvent::QuestionsSelfAnswered),
        "{logs:?}"
    );
    let state = rig.state();
    let questions = state.find_task(&tasks[0]).unwrap().member.questions();
    assert_eq!(questions.len(), 1);
    assert!(!questions[0].is_open());
}

/// Provokes `QuestionsSelfAnswered` through a lead that answers the checks itself, and adds it to `observed` when its
/// row was written as a warning.
pub(super) async fn record_questions_self_answered(observed: &mut std::collections::BTreeSet<LogEvent>) {
    let mut rig = checking_rig("script:edit-test,checks-lead-answers").await;
    rig.start().await;
    let (_, _tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.notification_with(TOLD).await;
    rig.stop().await.unwrap();

    let logs = Reader::open(&rig.home.history_file()).unwrap().daemon_logs().unwrap();
    for row in logs.iter().filter(|row| row.event() == LogEvent::QuestionsSelfAnswered) {
        assert_eq!(row.level(), agent_core::log::LogLevel::Warn);
        observed.insert(LogEvent::QuestionsSelfAnswered);
    }
}
