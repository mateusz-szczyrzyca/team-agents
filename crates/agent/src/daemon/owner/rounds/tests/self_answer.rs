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

/// Whether the history holds a `questions_self_answered` row, which the daemon writes when a run answers its own question.
fn self_answered_logged(rig: &Rig) -> bool {
    Reader::open(&rig.home.history_file())
        .and_then(|reader| reader.daemon_logs())
        .is_ok_and(|logs| logs.iter().any(|row| row.event() == LogEvent::QuestionsSelfAnswered))
}

// The name predates the rule: the run's own answer is not adopted. The question stays open for the human.
#[tokio::test]
async fn an_agent_answer_to_its_own_questions_is_adopted_as_before() {
    let mut rig = checking_rig("ask-answered,work").await;
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;

    rig.wait_for("the run's own answer to be logged", || self_answered_logged(&rig))
        .await;
    rig.stop().await.unwrap();

    assert_eq!(rig.runs(&tasks[0]), 1, "the run's own answer woke the lead again");
    let state = rig.state();
    let found = state.find_task(&tasks[0]).unwrap();
    assert_eq!(found.member.status(), TaskStatus::Questions);
    let questions = found.member.questions();
    assert_eq!(questions.len(), 1);
    assert!(questions[0].is_open(), "the run's answer closed the question");
    let copy = std::fs::read_to_string(questions_file(&rig, &tasks[0])).unwrap();
    // The instructions name the marker in running text; only a line of its own is the human's marker.
    assert!(
        !copy
            .lines()
            .any(|line| line.trim() == "**ANSWERED**" || line.trim_end() == "**Verdict:** a"),
        "{copy}"
    );
    assert!(
        rig.notifications()
            .iter()
            .all(|text| !text.contains("wrote the answers")),
        "{:?}",
        rig.notifications()
    );
    let logs = Reader::open(&rig.home.history_file()).unwrap().daemon_logs().unwrap();
    let run = found.member.runs()[0].id().to_string();
    let row = logs
        .iter()
        .find(|row| row.event() == LogEvent::QuestionsSelfAnswered)
        .unwrap_or_else(|| panic!("no questions_self_answered row in {logs:?}"));
    assert_eq!(row.task().map(ToString::to_string), Some(tasks[0].to_string()));
    assert_eq!(row.run().map(ToString::to_string), Some(run));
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

/// How many notices of a refused self-answer were sent.
fn self_answer_notices(rig: &Rig) -> usize {
    rig.notifications().iter().filter(|text| text.contains(TOLD)).count()
}

#[tokio::test]
async fn a_self_answer_left_saved_by_a_crash_before_the_run_was_judged_is_refused_after_the_restart() {
    let mut rig = checking_rig("script:edit-test,checks-lead-answers").await;
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.notification_with(TOLD).await;
    rig.stop().await.unwrap();

    // As the home of a daemon that went down after the questions were recorded and before the run was judged: no note
    // of the judgement, the time of the ask in the note, the lead's answer saved in the file.
    let number = NonZeroU32::MIN;
    std::fs::remove_file(rig.home.questions_run_judged_file(&tasks[0], number)).unwrap();
    std::fs::write(
        rig.home.questions_checked_since_file(&tasks[0], number),
        "2000-01-01T00:00:00Z",
    )
    .unwrap();
    let file = questions_file(&rig, &tasks[0]);
    let asked = std::fs::read_to_string(asked_copy(&rig, &tasks[0])).unwrap();
    std::fs::write(&file, answered(&asked)).unwrap();
    let told = self_answer_notices(&rig);

    rig.start().await;
    rig.wait_for("the saved answer to be refused again", || {
        self_answer_notices(&rig) > told
    })
    .await;
    rig.stop().await.unwrap();

    assert_eq!(waiting_number(&rig, &tasks[0]), Some(number));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), asked);
}

/// A version of the history's schema that no daemon of this build knows.
const NEWER_HISTORY_VERSION: u32 = 9_999;

/// Sets the schema version of the history at `path` and returns the one it had.
fn set_history_version(path: &std::path::Path, version: u32) -> u32 {
    let connection = rusqlite::Connection::open(path).unwrap();
    let before: u32 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    connection.pragma_update(None, "user_version", version).unwrap();
    before
}

#[tokio::test]
async fn an_answer_is_not_taken_while_the_history_cannot_be_read() {
    let mut rig = checking_rig("script:edit-test,checks-lead-holds").await;
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    // The lead's second run is live: it holds until the test lets it end.
    rig.prompt(&tasks[0], 2).await;
    let file = questions_file(&rig, &tasks[0]);
    let asked = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, answered(&asked)).unwrap();
    // A history of a newer version cannot be read by this daemon; its writer, already open, goes on.
    let history = rig.home.history_file();
    let version = set_history_version(&history, NEWER_HISTORY_VERSION);
    std::fs::write(rig.worktree(&tasks[0]).join(".fake-continue"), "").unwrap();

    // The run ends with its questions and is judged in the same step of the daemon, which a stop waits for.
    rig.status_is(&tasks[0], TaskStatus::Questions).await;
    rig.stop().await.unwrap();
    set_history_version(&history, version);

    assert_eq!(waiting_number(&rig, &tasks[0]), NonZeroU32::new(1));
    let logs = Reader::open(&history).unwrap().daemon_logs().unwrap();
    let row = logs
        .iter()
        .find(|row| row.event() == LogEvent::QuestionsSelfAnswered)
        .unwrap_or_else(|| panic!("no questions_self_answered row in {logs:?}"));
    assert_eq!(
        row.fields().get("evidence").and_then(serde_json::Value::as_str),
        Some("history unreadable")
    );
    assert_eq!(self_answer_notices(&rig), 0, "{:?}", rig.notifications());
}

/// Whether the note that the run that put the questions was judged exists for `task`'s questions number 1.
fn run_judged_note_exists(rig: &Rig, task: &TaskId) -> bool {
    rig.home.questions_run_judged_file(task, NonZeroU32::MIN).exists()
}

#[tokio::test]
async fn a_run_is_not_noted_as_judged_while_the_history_cannot_be_read_and_its_answer_is_refused_after_the_restart() {
    let mut rig = checking_rig("script:edit-test,checks-lead-answers-holds").await;
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    // The lead's second run is live: it has written its answers itself and holds until the test lets it end.
    rig.prompt(&tasks[0], 2).await;
    let file = questions_file(&rig, &tasks[0]);
    let asked = std::fs::read_to_string(asked_copy(&rig, &tasks[0])).unwrap();
    // A history of a newer version cannot be read by this daemon; its writer, already open, goes on.
    let history = rig.home.history_file();
    let version = set_history_version(&history, NEWER_HISTORY_VERSION);
    std::fs::write(rig.worktree(&tasks[0]).join(".fake-continue"), "").unwrap();

    rig.status_is(&tasks[0], TaskStatus::Questions).await;
    rig.stop().await.unwrap();
    set_history_version(&history, version);

    assert!(
        !run_judged_note_exists(&rig, &tasks[0]),
        "the run was noted as judged although its save was never looked at"
    );
    assert_eq!(self_answer_notices(&rig), 0, "{:?}", rig.notifications());

    rig.start().await;
    rig.wait_for("the lead's answer to be refused after the restart", || {
        self_answer_notices(&rig) > 0
    })
    .await;
    rig.stop().await.unwrap();

    assert_eq!(waiting_number(&rig, &tasks[0]), NonZeroU32::new(1));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), asked);
}

#[tokio::test]
async fn a_run_that_only_greps_the_questions_file_does_not_refuse_the_humans_answers() {
    let mut rig = checking_rig("script:edit-test,checks-lead-greps").await;
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.prompt(&tasks[0], 2).await;

    let file = questions_file(&rig, &tasks[0]);
    let asked = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, answered(&asked)).unwrap();
    std::fs::write(rig.worktree(&tasks[0]).join(".fake-continue"), "").unwrap();

    rig.wait_for("review asked or self-answer refused", || {
        let in_review = rig
            .state()
            .team(&team)
            .and_then(|found| found.item("1.1".parse().unwrap()))
            .is_some_and(|item| matches!(item.phase(), ItemPhase::InReview { reviews, .. } if reviews.len() == 2));
        in_review || self_answer_notices(&rig) > 0
    })
    .await;
    let state = rig.state();
    rig.stop().await.unwrap();

    assert!(
        matches!(
            state.team(&team).unwrap().item("1.1".parse().unwrap()).unwrap().phase(),
            ItemPhase::InReview { reviews, .. } if reviews.len() == 2
        ),
        "the human's answers must be taken when the lead only grepped the questions file"
    );
    let logs = Reader::open(&rig.home.history_file()).unwrap().daemon_logs().unwrap();
    assert!(
        logs.iter().all(|row| row.event() != LogEvent::QuestionsSelfAnswered),
        "{logs:?}"
    );
}

/// The text of the notice that answers saved while the history cannot be read are not taken yet.
const NOT_TAKEN: &str = "the daemon cannot read its history now";

/// How many times the owner judged a save that the history refused, as the daemon's log counts them: identical rows are
/// stored once with a repetition count. It is read from the database directly, because the history cannot be read while
/// a test makes it unreadable.
fn refused_judgements(rig: &Rig) -> i64 {
    let connection = rusqlite::Connection::open(rig.home.history_file()).unwrap();
    connection.busy_timeout(std::time::Duration::from_secs(5)).unwrap();
    connection
        .query_row(
            "SELECT COALESCE(SUM(count), 0) FROM daemon_logs WHERE event = ?1",
            [LogEvent::QuestionsSelfAnswered.as_str()],
            |row| row.get(0),
        )
        .unwrap()
}

#[tokio::test]
async fn an_answer_refused_while_the_history_cannot_be_read_is_taken_when_it_can_be_read_again() {
    let mut rig = checking_rig("script:edit-test,checks-lead-holds").await;
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    // The lead's second run is live: it holds until the test lets it end.
    rig.prompt(&tasks[0], 2).await;
    let file = questions_file(&rig, &tasks[0]);
    let asked = std::fs::read_to_string(&file).unwrap();
    // The history cannot be read while the human saves the answers and the run ends: the answers are refused.
    let history = rig.home.history_file();
    let version = set_history_version(&history, NEWER_HISTORY_VERSION);
    std::fs::write(&file, answered(&asked)).unwrap();
    std::fs::write(rig.worktree(&tasks[0]).join(".fake-continue"), "").unwrap();
    rig.status_is(&tasks[0], TaskStatus::Questions).await;
    // The refusal is logged while the history cannot be read. The history can be read again before the human would be
    // told, and the owner takes the answers on a later tick.
    rig.wait_for("the refusal to be logged", || refused_judgements(&rig) >= 1)
        .await;
    set_history_version(&history, version);
    rig.wait_for("the answers to be taken", || waiting_number(&rig, &tasks[0]).is_none())
        .await;
    rig.stop().await.unwrap();

    assert!(
        rig.notifications().iter().all(|text| !text.contains(NOT_TAKEN)),
        "{:?}",
        rig.notifications()
    );
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        answered(&asked),
        "the answers were written again"
    );
}

#[tokio::test]
async fn an_answer_that_stays_unreadable_tells_the_human_once() {
    let mut rig = checking_rig("script:edit-test,checks-lead-holds").await;
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.prompt(&tasks[0], 2).await;
    let file = questions_file(&rig, &tasks[0]);
    let asked = std::fs::read_to_string(&file).unwrap();
    let history = rig.home.history_file();
    let version = set_history_version(&history, NEWER_HISTORY_VERSION);
    std::fs::write(&file, answered(&asked)).unwrap();
    std::fs::write(rig.worktree(&tasks[0]).join(".fake-continue"), "").unwrap();
    rig.status_is(&tasks[0], TaskStatus::Questions).await;

    let text = rig.notification_with(NOT_TAKEN).await;
    assert!(
        text.contains(tasks[0].as_str()),
        "the notice must name the task: {text}"
    );
    // The owner goes on judging the refused save after the notice, while the history still cannot be read: wait for
    // several more judgements, each one a chance to tell the human again.
    let told_at = refused_judgements(&rig);
    rig.wait_for("the refused save to be judged again after the notice", || {
        refused_judgements(&rig) >= told_at + 3
    })
    .await;
    rig.stop().await.unwrap();
    set_history_version(&history, version);

    let notices = rig
        .notifications()
        .iter()
        .filter(|text| text.contains(NOT_TAKEN))
        .count();
    assert_eq!(notices, 1, "{:?}", rig.notifications());
}

#[tokio::test]
async fn a_plain_questions_file_refused_while_the_history_cannot_be_read_is_taken_later() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "ask-here,work"),
            investigator("inv-r1", SILENT),
            investigator("inv-r2", SILENT),
        ],
        5,
        false,
    )
    .await;
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.wait_for("the questions to be asked", || {
        waiting_number(&rig, &tasks[0]).is_some()
    })
    .await;
    let file = questions_file(&rig, &tasks[0]);
    let asked = std::fs::read_to_string(&file).unwrap();
    let history = rig.home.history_file();
    let version = set_history_version(&history, NEWER_HISTORY_VERSION);
    std::fs::write(&file, answered(&asked)).unwrap();
    rig.wait_for("the refusal to be logged", || refused_judgements(&rig) >= 1)
        .await;
    set_history_version(&history, version);
    rig.wait_for("the plain answers to be taken", || {
        waiting_number(&rig, &tasks[0]).is_none()
    })
    .await;
    rig.stop().await.unwrap();

    assert!(
        rig.notifications().iter().all(|text| !text.contains(NOT_TAKEN)),
        "{:?}",
        rig.notifications()
    );

    let logs = Reader::open(&history).unwrap().daemon_logs().unwrap();
    assert!(
        logs.iter().any(|row| row.event() == LogEvent::QuestionsAnswered),
        "the plain answers were not taken: {logs:?}"
    );
}

#[tokio::test]
async fn a_save_of_another_question_does_not_stop_the_judgement_of_the_refused_answers() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "ask-here,work"),
            investigator("inv-r1", SILENT),
            investigator("inv-r2", SILENT),
        ],
        5,
        false,
    )
    .await;
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.wait_for("the questions to be asked", || {
        waiting_number(&rig, &tasks[0]).is_some()
    })
    .await;
    let file = questions_file(&rig, &tasks[0]);
    let asked = std::fs::read_to_string(&file).unwrap();
    let history = rig.home.history_file();
    let version = set_history_version(&history, NEWER_HISTORY_VERSION);
    std::fs::write(&file, answered(&asked)).unwrap();
    rig.wait_for("the refusal to be logged", || refused_judgements(&rig) >= 1)
        .await;
    // A save of questions the task no longer waits for: it must not stop the retry of the refused question 1.
    let stale = rig.home.questions_file(&tasks[0], NonZeroU32::new(2).unwrap());
    std::fs::write(&stale, answered(&asked)).unwrap();
    let judged = refused_judgements(&rig);
    rig.wait_for("the refused save to be judged after the stale save", || {
        refused_judgements(&rig) >= judged + 3
    })
    .await;
    set_history_version(&history, version);
    rig.wait_for("the answers to be taken", || {
        waiting_number(&rig, &tasks[0]).is_none()
    })
    .await;
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn a_malformed_answered_file_is_not_announced_as_not_taken_while_the_history_is_readable() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "ask-here,work"),
            investigator("inv-r1", SILENT),
            investigator("inv-r2", SILENT),
        ],
        5,
        false,
    )
    .await;
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.wait_for("the questions to be asked", || {
        waiting_number(&rig, &tasks[0]).is_some()
    })
    .await;
    let file = questions_file(&rig, &tasks[0]);
    let asked = std::fs::read_to_string(&file).unwrap();
    // A second heading of question 1 makes the saved file unreadable; the history itself is fine.
    std::fs::write(
        &file,
        format!("{asked}\n## 1. A second heading of the same question\n\n**ANSWERED**\n"),
    )
    .unwrap();
    rig.wait_for("the saved file to be found unreadable", || {
        Reader::open(&rig.home.history_file())
            .and_then(|reader| reader.daemon_logs())
            .is_ok_and(|logs| {
                logs.iter()
                    .any(|row| row.event() == LogEvent::QuestionsFileInvalid)
            })
    })
    .await;
    // Time goes on in the test's clock while the owner ticks: a refused save would be told about after a minute.
    let start = agent_core::ids::Clock::now(rig.clock_of());
    rig.wait_for("the owner to tick for a while", || {
        (agent_core::ids::Clock::now(rig.clock_of()) - start).whole_seconds() >= 150
    })
    .await;
    rig.stop().await.unwrap();

    assert!(
        rig.notifications().iter().all(|text| !text.contains(NOT_TAKEN)),
        "{:?}",
        rig.notifications()
    );
    assert_eq!(waiting_number(&rig, &tasks[0]), NonZeroU32::new(1));
}
