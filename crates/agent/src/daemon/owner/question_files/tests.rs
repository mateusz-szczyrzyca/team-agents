//! Unit and daemon tests for setting aside stray questions files before the harness writes its own.

use std::num::NonZeroU32;
use std::path::Path;
use std::time::{Duration, Instant};

use agent_core::cli::ActivityEvent;
use agent_core::config::AbsolutePath;
use agent_core::ids::{ItemId, TaskId};
use agent_core::log::LogEvent;
use agent_core::questions::QuestionsFile;
use agent_core::state::{PlanKeeping, PlanReason, PlanStage, State, Timestamp};
use agent_core::status::TaskStatus;
use agent_runtime::history::Reader;
use agent_runtime::store::Home;

use super::super::fixture::{Daemon, PATIENCE, pair_state};
use super::super::plan::PlanQuestion;
use super::RecordsError;
use super::{SetAside, keep_as_asked, set_aside_stray};
use crate::fixtures::{at, solo_state, task, team_id};

/// Builds a temporary [`Home`] for unit tests.
fn temp_home() -> (tempfile::TempDir, Home) {
    let dir = tempfile::tempdir().unwrap();
    let root = AbsolutePath::try_from(dir.path().to_str().unwrap().to_owned()).unwrap();
    let home = Home::new(&root);
    (dir, home)
}

/// A valid task identifier for unit tests.
fn sample_task() -> TaskId {
    "task-20261205-090000-abcd".parse().unwrap()
}

/// Non-zero helper.
fn nz(value: u32) -> NonZeroU32 {
    NonZeroU32::new(value).unwrap()
}

#[tokio::test]
async fn absent_questions_file_returns_empty_and_creates_nothing() {
    let (_dir, home) = temp_home();
    let task_id = sample_task();
    let task_dir = home.task_dir(&task_id);
    std::fs::create_dir_all(&task_dir).unwrap();

    let result = set_aside_stray(&home, &task_id, nz(1), "harness text").await.unwrap();

    assert_eq!(result, SetAside::Empty);
    assert_eq!(std::fs::read_dir(&task_dir).unwrap().count(), 0);
}

#[tokio::test]
async fn identical_questions_file_returns_same_and_leaves_it_unchanged() {
    let (_dir, home) = temp_home();
    let task_id = sample_task();
    let path = home.questions_file(&task_id, nz(1));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "same text").unwrap();

    let result = set_aside_stray(&home, &task_id, nz(1), "same text").await.unwrap();

    assert_eq!(result, SetAside::Same);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "same text");
    assert!(!home.questions_set_aside_file(&task_id, nz(1), nz(1)).exists());
}

#[tokio::test]
async fn different_questions_file_is_moved_to_first_set_aside_copy() {
    let (_dir, home) = temp_home();
    let task_id = sample_task();
    let path = home.questions_file(&task_id, nz(1));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "old agent question").unwrap();

    let result = set_aside_stray(&home, &task_id, nz(1), "new harness question")
        .await
        .unwrap();

    let expected = home.questions_set_aside_file(&task_id, nz(1), nz(1));
    assert_eq!(result, SetAside::Moved(expected.clone()));
    assert!(!path.exists());
    assert_eq!(std::fs::read_to_string(&expected).unwrap(), "old agent question");
}

#[tokio::test]
async fn second_different_questions_file_uses_next_free_set_aside_number() {
    let (_dir, home) = temp_home();
    let task_id = sample_task();
    let path = home.questions_file(&task_id, nz(1));
    let first = home.questions_set_aside_file(&task_id, nz(1), nz(1));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&first, "earlier stray").unwrap();
    std::fs::write(&path, "second stray").unwrap();

    let result = set_aside_stray(&home, &task_id, nz(1), "new harness question")
        .await
        .unwrap();

    let second = home.questions_set_aside_file(&task_id, nz(1), nz(2));
    assert_eq!(result, SetAside::Moved(second.clone()));
    assert!(!path.exists());
    assert_eq!(std::fs::read_to_string(&first).unwrap(), "earlier stray");
    assert_eq!(std::fs::read_to_string(&second).unwrap(), "second stray");
}

#[tokio::test]
async fn invalid_utf8_questions_file_is_moved_aside_with_its_bytes_preserved() {
    let (_dir, home) = temp_home();
    let task_id = sample_task();
    let path = home.questions_file(&task_id, nz(1));
    let bytes = [0xff_u8, 0xfe, 0x00, 0x80];
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, bytes).unwrap();

    let result = set_aside_stray(&home, &task_id, nz(1), "new harness question")
        .await
        .unwrap();

    let expected = home.questions_set_aside_file(&task_id, nz(1), nz(1));
    assert_eq!(result, SetAside::Moved(expected.clone()));
    assert!(!path.exists());
    assert_eq!(std::fs::read(&expected).unwrap(), bytes);
}

#[tokio::test]
async fn write_plan_question_sets_aside_an_existing_agent_questions_file() {
    let agent_text = "# Questions — agent\n\n## 1. Mine?\n**Verdict:**\n";
    let daemon = Daemon::new(&solo_state(), None);
    let questions_path = daemon.questions_file(1, 1);
    std::fs::create_dir_all(questions_path.parent().unwrap()).unwrap();
    std::fs::write(&questions_path, agent_text).unwrap();

    let (mut owner, _sinks) = daemon.bare_owner().await;
    let located = owner.locate(&task(1)).unwrap();

    let written = owner
        .write_plan_question(
            &task(1),
            &located,
            &PlanReason::LostStep {
                steps: vec!["1.3".parse::<ItemId>().unwrap()],
            },
        )
        .await
        .unwrap();

    assert_eq!(written, PlanQuestion::Written);
    let text = std::fs::read_to_string(&questions_path).unwrap();
    let file = QuestionsFile::parse(&text).unwrap();
    let [entry] = file.entries() else {
        panic!("one question expected: {text}");
    };
    assert!(entry.body().contains("> ## Your plan lost a step"), "{text}");

    let set_aside_path = daemon.home.questions_set_aside_file(&task(1), nz(1), nz(1));
    assert_eq!(std::fs::read_to_string(&set_aside_path).unwrap(), agent_text);
}

/// An unreadable plan, matching `plan::tests`'s parse-error test.
const UNREADABLE_PLAN: &str = "1. Work\nnot a step — zażółć\n";

/// A daemon whose `[plan] bounces` is `bounces`.
fn with_bounces(state: &State, bounces: u32) -> Daemon {
    let daemon = Daemon::new(state, None);
    let config = std::fs::read_to_string(daemon.home.config_file()).unwrap();
    std::fs::write(
        daemon.home.config_file(),
        config.replace("[plan]\nbounces = 0\n", &format!("[plan]\nbounces = {bounces}\n")),
    )
    .unwrap();
    daemon
}

/// Waits until `condition` returns `true` or panics after [`PATIENCE`].
async fn wait_for(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + PATIENCE;
    while Instant::now() < deadline {
        if condition() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("timed out waiting for {what}");
}

/// Whether history already holds a `Write` step from task 1's run naming `questions_path`.
fn task_one_wrote(daemon: &Daemon, questions_path: &Path) -> bool {
    let Ok(reader) = Reader::open(&daemon.home.history_file()) else {
        return false;
    };
    let Ok(runs) = reader.runs_of_team(&team_id(0)) else {
        return false;
    };
    runs.into_iter()
        .filter(|row| row.start.value.task == task(1))
        .any(|row| {
            reader.steps(&row.start.value.run).is_ok_and(|steps| {
                steps.into_iter().any(|stored| {
                    matches!(
                        &stored.value.event,
                        ActivityEvent::FileEdit { path } if Path::new(path) == questions_path
                    )
                })
            })
        })
}

/// Whether `daemon_logs` in history holds a [`LogEvent::QuestionsSelfAnswered`] row.
fn has_self_answered_log(daemon: &Daemon) -> bool {
    Reader::open(&daemon.home.history_file())
        .and_then(|reader| reader.daemon_logs())
        .is_ok_and(|logs| logs.iter().any(|row| row.event() == LogEvent::QuestionsSelfAnswered))
}

#[tokio::test]
async fn keep_as_asked_writes_asked_copy_and_checked_since_marker() {
    let (_dir, home) = temp_home();
    let task_id = sample_task();
    std::fs::create_dir_all(home.task_dir(&task_id)).unwrap();
    let now: Timestamp = at(42);
    let text = "# Questions — plan — zażółć\n\n## 1. Go on?\n**Verdict:**\n";

    keep_as_asked(&home, &task_id, nz(1), text, now, 0o600).await.unwrap();

    assert_eq!(
        std::fs::read_to_string(home.questions_asked_file(&task_id, nz(1))).unwrap(),
        text
    );
    assert_eq!(
        std::fs::read_to_string(home.questions_checked_since_file(&task_id, nz(1))).unwrap(),
        now.to_string()
    );
}

#[tokio::test]
async fn a_team_run_answering_a_plan_question_is_refused_and_the_file_restored() {
    let mut daemon = with_bounces(&pair_state(), 1);
    let coord_dir = daemon.scenario(1, &format!("answer-path:records/{}/questions-1.md", task(2)));
    let member_dir = daemon.scenario(2, "done");
    std::fs::create_dir_all(member_dir.join(".agent")).unwrap();
    std::fs::write(member_dir.join(".agent/plan.md"), UNREADABLE_PLAN).unwrap();
    daemon.start().await;

    daemon
        .state_where("task 2 to reach questions with question 1 open", |s| {
            s.find_task(&task(2)).is_some_and(|f| {
                f.member.status() == TaskStatus::Questions
                    && f.member.open_question().map(agent_core::state::Question::number) == Some(nz(1))
            })
        })
        .await;
    let asked_path = daemon.home.questions_asked_file(&task(2), nz(1));
    assert!(asked_path.exists(), "asked copy must exist at {}", asked_path.display());

    let questions_path = daemon.questions_file(2, 1);
    std::fs::write(coord_dir.join(".fake-continue"), "").unwrap();
    wait_for("task 1 Write step in history", || {
        task_one_wrote(&daemon, &questions_path)
    })
    .await;

    std::fs::write(coord_dir.join(".fake-write"), "").unwrap();
    wait_for("QuestionsSelfAnswered log row", || has_self_answered_log(&daemon)).await;
    let state = daemon.state();
    daemon.stop().await.unwrap();

    assert!(has_self_answered_log(&daemon));
    let member = state.find_task(&task(2)).unwrap().member;
    assert_eq!(member.status(), TaskStatus::Questions);
    assert_eq!(
        member.open_question().map(agent_core::state::Question::number),
        Some(nz(1))
    );
    assert_eq!(
        std::fs::read_to_string(&questions_path).unwrap(),
        std::fs::read_to_string(&asked_path).unwrap()
    );
    assert_eq!(
        member.plan().map(PlanKeeping::stage),
        Some(PlanStage::Asked { question: nz(1) })
    );
}

#[tokio::test]
async fn the_humans_save_of_a_plan_question_is_taken() {
    let mut daemon = with_bounces(&solo_state(), 1);
    let dir = daemon.scenario(1, "done");
    std::fs::create_dir_all(dir.join(".agent")).unwrap();
    std::fs::write(dir.join(".agent/plan.md"), UNREADABLE_PLAN).unwrap();
    daemon.start().await;

    daemon.status_is(1, TaskStatus::Questions).await;
    let questions_path = daemon.questions_file(1, 1);
    let asked = std::fs::read_to_string(&questions_path).unwrap();
    let answered = format!("{}\n**ANSWERED**\n", asked.replace("**Verdict:**", "**Verdict:** a"));
    std::fs::write(&questions_path, answered).unwrap();

    daemon
        .state_where("solo plan stage to leave Asked", |s| {
            s.find_task(&task(1))
                .and_then(|f| f.member.plan())
                .is_some_and(|plan| !matches!(plan.stage(), PlanStage::Asked { .. }))
        })
        .await;
    daemon.stop().await.unwrap();

    assert!(!has_self_answered_log(&daemon));
}

// Predates K1: the run's answer to the copy used to be taken; now it is refused, as in the test above.
#[tokio::test]
async fn an_earlier_version_plan_question_without_asked_copy_takes_a_team_run_answer() {
    let mut daemon = with_bounces(&pair_state(), 1);
    let coord_dir = daemon.scenario(1, &format!("answer-path:records/{}/questions-1.md", task(2)));
    let member_dir = daemon.scenario(2, "done");
    std::fs::create_dir_all(member_dir.join(".agent")).unwrap();
    std::fs::write(member_dir.join(".agent/plan.md"), UNREADABLE_PLAN).unwrap();
    daemon.start().await;

    daemon
        .state_where("task 2 to reach questions with question 1 open", |s| {
            s.find_task(&task(2)).is_some_and(|f| {
                f.member.status() == TaskStatus::Questions
                    && f.member.open_question().map(agent_core::state::Question::number) == Some(nz(1))
            })
        })
        .await;
    let asked_path = daemon.home.questions_asked_file(&task(2), nz(1));
    assert!(asked_path.exists(), "asked copy must exist before deleting it");
    std::fs::remove_file(&asked_path).unwrap();

    let questions_path = daemon.questions_file(2, 1);
    std::fs::write(coord_dir.join(".fake-continue"), "").unwrap();
    wait_for("task 1 Write step in history", || {
        task_one_wrote(&daemon, &questions_path)
    })
    .await;

    std::fs::write(coord_dir.join(".fake-write"), "").unwrap();
    wait_for("QuestionsSelfAnswered log row", || has_self_answered_log(&daemon)).await;
    let state = daemon.state();
    daemon.stop().await.unwrap();

    assert!(has_self_answered_log(&daemon));
    let member = state.find_task(&task(2)).unwrap().member;
    assert_eq!(member.status(), TaskStatus::Questions);
    assert_eq!(
        member.open_question().map(agent_core::state::Question::number),
        Some(nz(1))
    );
}

#[tokio::test]
async fn tier_question_keeps_self_answer_markers() {
    let mut value = serde_json::to_value(solo_state()).unwrap();
    value["teams"][0]["tier_waits"] = serde_json::json!({"1.1": "investigator"});
    let state: State = serde_json::from_value(value).unwrap();
    let daemon = Daemon::new(&state, None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.ask_tier_waits(&team_id(0)).await.unwrap();
    let text = std::fs::read(daemon.questions_file(1, 1)).unwrap();
    assert_ne!(text, [] as [u8; 0]);
    assert_eq!(
        std::fs::read(daemon.home.questions_asked_file(&task(1), nz(1))).unwrap(),
        text
    );
    assert!(daemon.home.questions_checked_since_file(&task(1), nz(1)).exists());
}

#[test]
fn a_run_answer_is_taken_out_of_the_copy_of_its_questions() {
    let text = "## 1. Split?\na) yes\n**Verdict:** a)\nbecause it is small\n\n**ANSWERED**\n";

    let (copy, taken) = super::without_run_answers(text);

    assert_eq!(copy, "## 1. Split?\na) yes\n**Verdict:**\n\n");
    assert!(taken);
}

#[test]
fn a_questions_text_without_answers_is_kept_as_it_is() {
    let text = "## 1. Split?\na) yes\n**Verdict:**\n";

    let (copy, taken) = super::without_run_answers(text);

    assert_eq!(copy, text);
    assert!(!taken);
}

#[test]
fn a_label_after_a_run_verdict_is_kept_for_the_human() {
    let text = "## 1. Split?\n**Verdict:** a)\n**Recommended:** a) small\n";

    let (copy, taken) = super::without_run_answers(text);

    assert_eq!(copy, "## 1. Split?\n**Verdict:**\n**Recommended:** a) small\n");
    assert!(taken);
}

/// The copy of a run's text, read back by the parser: whether it still holds a verdict or the marker.
fn copy_holds_an_answer(copy: &str) -> bool {
    let file = QuestionsFile::parse(copy).unwrap();
    file.is_answered() || file.entries().iter().any(|entry| entry.verdict().is_some())
}

#[test]
fn a_spaced_verdict_label_and_marker_are_taken_out_of_the_copy() {
    let text = "## 1. Split?\n** Verdict :** a)\n\n** ANSWERED **\n";

    let (copy, taken) = super::without_run_answers(text);

    assert!(taken);
    assert!(!copy_holds_an_answer(&copy), "the copy still holds an answer: {copy:?}");
}

#[test]
fn a_verdict_answered_under_a_blank_line_is_taken_out_of_the_copy() {
    let text = "## 1. Split?\n**Verdict:**\n\na) yes\n**ANSWERED**\n";

    let (copy, taken) = super::without_run_answers(text);

    assert!(taken);
    assert!(!copy_holds_an_answer(&copy), "the copy still holds an answer: {copy:?}");
}

#[tokio::test]
async fn a_moved_question_keeps_no_name_in_the_task_directory_that_can_change_the_record() {
    let (_dir, home) = temp_home();
    let task_id = sample_task();
    let task_dir = home.task_dir(&task_id);
    std::fs::create_dir_all(&task_dir).unwrap();
    let from = home.task_dir(&task_id).join("questions-1.md");
    std::fs::write(&from, "## 1. Split?\n").unwrap();
    // A second name of the same file in the task's directory: a run that wrote it before the upgrade keeps it.
    let alias = task_dir.join("alias.md");
    std::fs::hard_link(&from, &alias).unwrap();

    super::move_to_records(&home, &task_id, nz(1)).await.unwrap();
    std::fs::write(&alias, "**Verdict:** a)\n**ANSWERED**\n").unwrap();

    let record = std::fs::read_to_string(home.questions_file(&task_id, nz(1))).unwrap();
    assert_eq!(record, "## 1. Split?\n");
}

#[tokio::test]
async fn a_symbolic_link_in_the_task_directory_is_not_moved_into_the_records() {
    let (dir, home) = temp_home();
    let task_id = sample_task();
    let task_dir = home.task_dir(&task_id);
    std::fs::create_dir_all(&task_dir).unwrap();
    let target = dir.path().join("elsewhere.md");
    std::fs::write(&target, "## 1. Split?\n").unwrap();
    let link = task_dir.join("questions-1.md");
    std::os::unix::fs::symlink(&target, &link).unwrap();

    let result = super::move_to_records(&home, &task_id, nz(1)).await;

    assert!(
        matches!(result, Err(RecordsError::NotPlainFile { ref path }) if *path == link),
        "{result:?}"
    );
    assert!(!home.questions_file(&task_id, nz(1)).exists());
}

/// A baseline question of task 1 in the task's directory, as an earlier version left it, with its file written.
fn baseline_question_file(daemon: &Daemon) -> std::path::PathBuf {
    let path = daemon.home.task_dir(&task(1)).join("questions-1.md");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "## 1. Split?\na) yes\n").unwrap();
    path
}

#[tokio::test]
async fn an_open_question_of_an_earlier_version_moves_into_the_records_at_start() {
    use agent_core::config::AbsolutePath;
    use agent_core::state::Question;
    use std::str::FromStr;

    let daemon = Daemon::new(&solo_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let path = baseline_question_file(&daemon);
    {
        let (_, mut member) = owner.parts.state.find_task_mut(&task(1)).unwrap();
        member
            .begin_run("run-20261205-093000-0001".parse().unwrap(), at(2), None)
            .unwrap();
        member
            .ask_question(Question::new(
                nz(1),
                AbsolutePath::from_str(path.to_str().unwrap()).unwrap(),
                at(1),
            ))
            .unwrap();
    }

    owner.migrate_baseline_questions().await.unwrap();

    let records = daemon.home.questions_file(&task(1), nz(1));
    assert!(records.exists(), "the question is not in the records");
    assert!(!path.exists(), "the question is still in the task's directory");
    let member = owner.parts.state.find_task(&task(1)).unwrap().member;
    assert_eq!(member.questions()[0].file().as_path(), records);
}

#[tokio::test]
async fn an_answered_question_of_an_earlier_version_moves_into_the_records_at_start() {
    use agent_core::config::AbsolutePath;
    use agent_core::state::{AnsweredVia, Question};
    use std::str::FromStr;

    let daemon = Daemon::new(&solo_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let path = baseline_question_file(&daemon);
    {
        let (_, mut member) = owner.parts.state.find_task_mut(&task(1)).unwrap();
        member
            .begin_run("run-20261205-093000-0001".parse().unwrap(), at(2), None)
            .unwrap();
        member
            .ask_question(Question::new(
                nz(1),
                AbsolutePath::from_str(path.to_str().unwrap()).unwrap(),
                at(1),
            ))
            .unwrap();
        member
            .answer_question(nz(1), at(3), AnsweredVia::SavedFile, None)
            .unwrap();
    }

    owner.migrate_baseline_questions().await.unwrap();

    let records = daemon.home.questions_file(&task(1), nz(1));
    assert!(records.exists(), "the answered question is not in the records");
    assert!(!path.exists(), "the answered question is still in the task's directory");
    let member = owner.parts.state.find_task(&task(1)).unwrap().member;
    assert_eq!(member.questions()[0].file().as_path(), records);
}

#[tokio::test]
async fn a_run_copy_is_refreshed_with_the_run_s_last_text_while_the_human_has_not_touched_it() {
    let (_dir, home) = temp_home();
    let task_id = sample_task();
    super::take_run_file(&home, &task_id, nz(1), "## 1. First?\n", 0o600)
        .await
        .unwrap();

    super::take_run_file(&home, &task_id, nz(1), "## 1. First?\n## 2. Second?\n", 0o600)
        .await
        .unwrap();

    let copy = std::fs::read_to_string(home.questions_file(&task_id, nz(1))).unwrap();
    assert_eq!(copy, "## 1. First?\n## 2. Second?\n");
}

#[tokio::test]
async fn a_run_copy_the_human_changed_is_kept_when_the_run_writes_again() {
    let (_dir, home) = temp_home();
    let task_id = sample_task();
    super::take_run_file(&home, &task_id, nz(1), "## 1. First?\n", 0o600)
        .await
        .unwrap();
    let human = "## 1. First?\n**Verdict:** a) partly\n";
    std::fs::write(home.questions_file(&task_id, nz(1)), human).unwrap();

    super::take_run_file(&home, &task_id, nz(1), "## 1. First?\n## 2. Second?\n", 0o600)
        .await
        .unwrap();

    let copy = std::fs::read_to_string(home.questions_file(&task_id, nz(1))).unwrap();
    assert_eq!(copy, human);
}

#[tokio::test]
async fn a_harness_question_in_the_records_gets_its_instructions() {
    use crate::fixtures::at;

    let daemon = Daemon::new(&solo_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let path = daemon.home.questions_file(&task(1), nz(1));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "## 1. Plan?\na) yes\n").unwrap();
    {
        let (_, mut member) = owner.parts.state.find_task_mut(&task(1)).unwrap();
        member
            .begin_run("run-20261205-093000-0001".parse().unwrap(), at(2), None)
            .unwrap();
    }
    let located = owner.locate(&task(1)).unwrap();

    owner
        .ask(
            &task(1),
            &located,
            at(5),
            &mut Vec::new(),
            crate::daemon::owner::QuestionOrigin::Harness,
        )
        .await
        .unwrap();

    let copy = std::fs::read_to_string(&path).unwrap();
    assert!(copy.contains("agent answer"), "the copy has no instructions: {copy:?}");
}

/// Begins a run of task 1 and asks its questions in `origin`, returning whether the questions were recorded.
async fn ask_task_one(owner: &mut crate::daemon::owner::Owner, origin: crate::daemon::owner::QuestionOrigin) -> bool {
    use crate::fixtures::at;

    {
        let (_, mut member) = owner.parts.state.find_task_mut(&task(1)).unwrap();
        member
            .begin_run("run-20261205-093000-0001".parse().unwrap(), at(2), None)
            .unwrap();
    }
    let located = owner.locate(&task(1)).unwrap();
    let asked = owner
        .ask(&task(1), &located, at(5), &mut Vec::new(), origin)
        .await
        .unwrap();
    matches!(asked, crate::daemon::owner::Asked::Recorded(_))
}

#[tokio::test]
async fn a_run_file_taken_into_the_records_is_set_aside_in_the_task_directory() {
    use crate::daemon::owner::QuestionOrigin;

    let daemon = Daemon::new(&solo_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let run_file = daemon.home.run_questions_file(&task(1), nz(1));
    std::fs::create_dir_all(run_file.parent().unwrap()).unwrap();
    std::fs::write(&run_file, "## 1. Split?\na) yes\n").unwrap();

    assert!(ask_task_one(&mut owner, QuestionOrigin::Run).await);

    assert!(!run_file.exists(), "the run's file is still where the run wrote it");
    let set_aside = daemon.home.run_questions_set_aside_file(&task(1), nz(1), nz(1));
    assert!(set_aside.exists(), "the run's file was not set aside at {set_aside:?}");
    assert!(daemon.home.questions_file(&task(1), nz(1)).exists());
}

#[tokio::test]
async fn an_unreadable_run_file_is_not_replaced_by_the_copy_in_the_records() {
    use crate::daemon::owner::QuestionOrigin;

    let daemon = Daemon::new(&solo_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let copy = daemon.home.questions_file(&task(1), nz(1));
    std::fs::create_dir_all(copy.parent().unwrap()).unwrap();
    std::fs::write(&copy, "## 1. Earlier copy?\n").unwrap();
    let run_file = daemon.home.run_questions_file(&task(1), nz(1));
    std::fs::create_dir_all(run_file.parent().unwrap()).unwrap();
    std::fs::write(&run_file, "not a questions file\n").unwrap();

    assert!(!ask_task_one(&mut owner, QuestionOrigin::Run).await);

    let member = owner.parts.state.find_task(&task(1)).unwrap().member;
    assert!(
        member.questions().is_empty(),
        "the copy was asked in place of the run's file"
    );
}

#[tokio::test]
async fn a_harness_question_is_read_from_the_records_not_from_a_run_file() {
    use crate::daemon::owner::QuestionOrigin;

    let daemon = Daemon::new(&solo_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let run_file = daemon.home.run_questions_file(&task(1), nz(1));
    std::fs::create_dir_all(run_file.parent().unwrap()).unwrap();
    std::fs::write(&run_file, "## 1. Stale run question?\n").unwrap();
    let copy = daemon.home.questions_file(&task(1), nz(1));
    std::fs::create_dir_all(copy.parent().unwrap()).unwrap();
    std::fs::write(&copy, "## 1. Harness question?\n").unwrap();

    assert!(ask_task_one(&mut owner, QuestionOrigin::Harness).await);

    let text = std::fs::read_to_string(&copy).unwrap();
    assert!(text.contains("Harness question?"), "{text:?}");
    assert!(!text.contains("Stale run question?"), "{text:?}");
    assert!(run_file.exists(), "a harness question touched the run's file");
}

#[tokio::test]
async fn a_save_of_the_copy_after_a_run_answered_its_own_questions_does_not_take_the_answer() {
    use crate::daemon::owner::QuestionOrigin;
    use crate::daemon::questions::watch::Saved;

    let daemon = Daemon::new(&solo_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let run_file = daemon.home.run_questions_file(&task(1), nz(1));
    std::fs::create_dir_all(run_file.parent().unwrap()).unwrap();
    std::fs::write(&run_file, "## 1. Split?\na) yes\n**Verdict:** a)\n\n**ANSWERED**\n").unwrap();
    assert!(ask_task_one(&mut owner, QuestionOrigin::Run).await);
    let copy = daemon.home.questions_file(&task(1), nz(1));
    let asked = std::fs::read_to_string(&copy).unwrap();
    assert!(
        !copy_holds_an_answer(&asked),
        "the copy holds the run's answer: {asked:?}"
    );

    owner
        .adopt_saved_file(Saved {
            task: task(1),
            number: nz(1),
        })
        .await
        .unwrap();

    let member = owner.parts.state.find_task(&task(1)).unwrap().member;
    assert!(
        matches!(member.questions()[0].state(), agent_core::state::QuestionState::Open),
        "the question was answered without the human"
    );
    assert_eq!(std::fs::read_to_string(&copy).unwrap(), asked);
}

/// An answered question of an earlier version is moved at start, and the file the answers are read from is the one in
/// the records, as the start of the next run reads it.
#[tokio::test]
async fn a_moved_answered_baseline_question_is_read_from_the_records_at_start() {
    use agent_core::config::AbsolutePath;
    use agent_core::state::{AnsweredVia, Question};
    use std::str::FromStr;

    let daemon = Daemon::new(&solo_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let path = baseline_question_file(&daemon);
    {
        let (_, mut member) = owner.parts.state.find_task_mut(&task(1)).unwrap();
        member
            .begin_run("run-20261205-093000-0001".parse().unwrap(), at(2), None)
            .unwrap();
        member
            .ask_question(Question::new(
                nz(1),
                AbsolutePath::from_str(path.to_str().unwrap()).unwrap(),
                at(1),
            ))
            .unwrap();
        member
            .answer_question(nz(1), at(3), AnsweredVia::SavedFile, None)
            .unwrap();
    }

    owner.migrate_baseline_questions().await.unwrap();

    let records = daemon.home.questions_file(&task(1), nz(1));
    let member = owner.parts.state.find_task(&task(1)).unwrap().member;
    let recorded = member.questions()[0].file().as_path().to_path_buf();
    assert_eq!(recorded, records, "the state keeps the old file");
    let loaded = crate::daemon::questions::read(&recorded).await;
    assert!(
        loaded.is_ok(),
        "the start reads the answers from {}",
        recorded.display()
    );
}

/// A daemon whose task 1 waits for question 1 in the file an earlier version left in the task's directory: the state
/// names that file, and the file holds the question as the earlier version wrote it.
fn daemon_with_a_baseline_question() -> Daemon {
    use agent_core::config::AbsolutePath;
    use agent_core::state::Question;
    use std::str::FromStr;

    let daemon = Daemon::new(&solo_state(), None);
    let legacy = daemon.home.task_dir(&task(1)).join("questions-1.md");
    std::fs::create_dir_all(daemon.home.task_dir(&task(1))).unwrap();
    std::fs::write(&legacy, "## 1. Which store?\na) disk\nb) memory\n").unwrap();
    let mut state = solo_state();
    {
        use agent_core::state::RunEnd;
        use agent_core::status::RunOutcome;

        let (_, mut member) = state.find_task_mut(&task(1)).unwrap();
        member
            .begin_run("run-20261205-093000-0001".parse().unwrap(), at(0), None)
            .unwrap();
        member.transition(agent_core::status::TaskStatus::Running).unwrap();
        member
            .ask_question(Question::new(
                nz(1),
                AbsolutePath::from_str(legacy.to_str().unwrap()).unwrap(),
                at(0),
            ))
            .unwrap();
        member
            .end_run(
                at(0),
                RunEnd::Reported {
                    outcome: RunOutcome::Questions,
                },
            )
            .unwrap();
        member.transition(agent_core::status::TaskStatus::Questions).unwrap();
    }
    std::fs::write(daemon.home.state_file(), state.to_json().unwrap()).unwrap();
    daemon.scenario(1, "done");
    daemon
}

/// The human answered the question of an earlier version in its file before the upgrade: the daemon moves the file into
/// the records when it starts, takes the answer from there, and the next run starts with it; the file in the task's
/// directory is gone.
#[tokio::test]
async fn a_baseline_question_answered_before_the_upgrade_starts_the_next_run_with_the_answer() {
    use agent_core::questions::Verdict;

    let mut daemon = daemon_with_a_baseline_question();
    let legacy = daemon.home.task_dir(&task(1)).join("questions-1.md");
    let mut file = QuestionsFile::parse(&std::fs::read_to_string(&legacy).unwrap()).unwrap();
    file.set_verdict(nz(1), Some(Verdict::from_text("memory").unwrap().unwrap()))
        .unwrap();
    file.mark_answered();
    std::fs::write(&legacy, file.render()).unwrap();

    daemon.start().await;
    let records = daemon.home.questions_file(&task(1), nz(1));
    daemon.status_is(1, TaskStatus::Done).await;
    assert!(records.exists(), "the question is not in the records");
    assert!(!legacy.exists(), "the question is still in the task's directory");
    let prompt = daemon.recorded(1, ".fake-args");
    assert!(prompt.contains("memory"), "{prompt}");
    daemon.stop().await.unwrap();
}

/// A run that asks and then writes the answer into its own questions file while it goes does not answer its question:
/// the task waits, every row that logs the self-answer names the task and the run, and the answer the human saves in the
/// records is the one the next run is told.
#[tokio::test]
async fn a_run_answer_written_while_it_goes_is_logged_with_its_run_and_the_humans_save_is_taken() {
    use agent_core::questions::Verdict;

    let mut daemon = Daemon::new(&solo_state(), None);
    let run_file = daemon.run_questions_file(1, 1);
    let worktree = daemon.scenario(1, &format!("questions-then-answer-own {}", run_file.display()));
    daemon.start().await;
    wait_for("the run's questions file", || run_file.exists()).await;
    std::fs::write(worktree.join(".fake-continue"), "").unwrap();
    wait_for("the self-answer row", || has_self_answered_log(&daemon)).await;
    daemon.status_is(1, TaskStatus::Questions).await;

    let copy = daemon.questions_file(1, 1);
    assert!(
        !copy_holds_an_answer(&std::fs::read_to_string(&copy).unwrap()),
        "the copy in the records holds the run's answer"
    );
    let rows = Reader::open(&daemon.home.history_file())
        .and_then(|reader| reader.daemon_logs())
        .unwrap()
        .into_iter()
        .filter(|row| row.event() == LogEvent::QuestionsSelfAnswered)
        .collect::<Vec<_>>();
    assert!(!rows.is_empty(), "no self-answer row was logged");
    for row in &rows {
        assert_eq!(row.task(), Some(&task(1)), "a self-answer row names no task");
        assert!(row.run().is_some(), "a self-answer row names no run");
    }

    daemon.scenario(1, "done");
    let mut file = QuestionsFile::parse(&std::fs::read_to_string(&copy).unwrap()).unwrap();
    file.set_verdict(nz(1), Some(Verdict::from_text("memory").unwrap().unwrap()))
        .unwrap();
    file.mark_answered();
    std::fs::write(&copy, file.render()).unwrap();

    daemon.status_is(1, TaskStatus::Done).await;
    let prompt = daemon.recorded(1, ".fake-args");
    assert!(prompt.contains("memory"), "{prompt}");
    daemon.stop().await.unwrap();
}

/// A save of the run's own questions file after the run ended is not an answer either: the task keeps waiting, and the row
/// that logs it names the task and the run.
#[tokio::test]
async fn a_self_answer_saved_after_the_run_ended_names_the_task_and_the_run() {
    let mut daemon = Daemon::new(&solo_state(), None);
    let run_file = daemon.run_questions_file(1, 1);
    daemon.scenario(1, &format!("questions {}", run_file.display()));
    daemon.start().await;
    daemon.status_is(1, TaskStatus::Questions).await;
    let copy = daemon.questions_file(1, 1);
    let asked = std::fs::read_to_string(&copy).unwrap();

    std::fs::create_dir_all(run_file.parent().unwrap()).unwrap();
    std::fs::write(
        &run_file,
        "## 1. Which store?\na) memory\n\n**Verdict:** a)\n\n**ANSWERED**\n",
    )
    .unwrap();

    wait_for("the self-answer row", || has_self_answered_log(&daemon)).await;
    let state = daemon.state();
    assert_eq!(std::fs::read_to_string(&copy).unwrap(), asked, "the copy changed");
    let member = state.find_task(&task(1)).unwrap().member;
    assert_eq!(member.status(), TaskStatus::Questions);
    let rows = Reader::open(&daemon.home.history_file())
        .and_then(|reader| reader.daemon_logs())
        .unwrap()
        .into_iter()
        .filter(|row| row.event() == LogEvent::QuestionsSelfAnswered)
        .collect::<Vec<_>>();
    assert_ne!(rows.len(), 0);
    for row in &rows {
        assert_eq!(row.task(), Some(&task(1)), "a self-answer row names no task");
        assert!(row.run().is_some(), "a self-answer row names no run");
    }
    daemon.stop().await.unwrap();
}

/// The human's answer saved in the records copy is an answer: the task goes on with it, and no self-answer row is logged
/// for the save.
#[tokio::test]
async fn a_human_save_in_the_records_logs_no_self_answer_row() {
    use agent_core::questions::Verdict;

    let mut daemon = Daemon::new(&solo_state(), None);
    let run_file = daemon.run_questions_file(1, 1);
    daemon.scenario(1, &format!("questions {}", run_file.display()));
    daemon.start().await;
    daemon.status_is(1, TaskStatus::Questions).await;
    daemon.scenario(1, "done");
    let copy = daemon.questions_file(1, 1);
    let mut file = QuestionsFile::parse(&std::fs::read_to_string(&copy).unwrap()).unwrap();
    file.set_verdict(nz(1), Some(Verdict::from_text("memory").unwrap().unwrap()))
        .unwrap();
    file.mark_answered();
    std::fs::write(&copy, file.render()).unwrap();

    daemon.status_is(1, TaskStatus::Done).await;
    assert!(
        !has_self_answered_log(&daemon),
        "the human's save was logged as a run's answer"
    );
    daemon.stop().await.unwrap();
}

/// A marker a run plants in the task's directory after the upgrade is not promoted into the records when the open
/// questions are looked at again: the files move once, at the start, and only the questions the state still names in
/// the task's directory.
#[tokio::test]
async fn a_marker_planted_after_the_move_is_not_promoted_by_a_rescan() {
    use agent_core::config::AbsolutePath;
    use agent_core::state::Question;
    use std::str::FromStr;

    let daemon = Daemon::new(&solo_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let path = baseline_question_file(&daemon);
    {
        let (_, mut member) = owner.parts.state.find_task_mut(&task(1)).unwrap();
        member
            .begin_run("run-20261205-093000-0001".parse().unwrap(), at(2), None)
            .unwrap();
        member
            .ask_question(Question::new(
                nz(1),
                AbsolutePath::from_str(path.to_str().unwrap()).unwrap(),
                at(1),
            ))
            .unwrap();
    }
    owner.migrate_baseline_questions().await.unwrap();

    let planted = daemon.home.task_dir(&task(1)).join("questions-1.checked-since");
    std::fs::write(&planted, "2999-01-01T00:00:00Z").unwrap();
    owner.adopt_open_questions().await.unwrap();

    assert!(
        planted.exists(),
        "the planted marker was moved out of the task's directory"
    );
    assert!(
        !daemon
            .home
            .records_dir(&task(1))
            .join("questions-1.checked-since")
            .exists(),
        "the planted marker was promoted into the records"
    );
}

/// Writes the copy of question `number` of `task` into the records, as a run's copy is written before the run ends.
fn write_copy(home: &Home, task: &TaskId, number: u32, asked: bool) {
    std::fs::create_dir_all(home.records_dir(task)).unwrap();
    std::fs::write(home.questions_file(task, nz(number)), "## 1. Split?\na) yes\n").unwrap();
    if asked {
        std::fs::write(home.questions_asked_file(task, nz(number)), "## 1. Split?\na) yes\n").unwrap();
    }
}

#[tokio::test]
async fn a_copy_no_question_asked_for_is_cleared_from_the_records() {
    let (_dir, home) = temp_home();
    let task = sample_task();
    write_copy(&home, &task, 1, false);

    super::clear_unasked_copy(&home, &task, nz(1)).await.unwrap();

    assert!(
        !home.questions_file(&task, nz(1)).exists(),
        "a stale copy is still in the records"
    );
}

#[tokio::test]
async fn a_copy_with_an_asked_copy_is_kept_in_the_records() {
    let (_dir, home) = temp_home();
    let task = sample_task();
    write_copy(&home, &task, 1, true);

    super::clear_unasked_copy(&home, &task, nz(1)).await.unwrap();

    assert!(
        home.questions_file(&task, nz(1)).exists(),
        "the harness's own copy was cleared"
    );
}

#[tokio::test]
async fn clearing_with_no_copy_in_the_records_changes_nothing() {
    let (_dir, home) = temp_home();
    let task = sample_task();

    super::clear_unasked_copy(&home, &task, nz(1)).await.unwrap();

    assert!(!home.questions_file(&task, nz(1)).exists());
}

#[tokio::test]
async fn a_records_directory_that_cannot_be_made_is_a_directory_error() {
    let (_dir, home) = temp_home();
    let task = sample_task();
    std::fs::create_dir_all(home.records_dir(&task).parent().unwrap()).unwrap();
    std::fs::write(home.records_dir(&task), "not a directory").unwrap();

    let error = super::ensure_records(&home, &task)
        .await
        .expect_err("a file is in the way of the records");

    assert!(
        matches!(error, super::RecordsDirectoryError::Create { .. }),
        "the records directory failed with {error:?}"
    );
}

/// A run whose questions file is corrupted after the daemon published its copy does not hand the copy's questions to the
/// human: the run's own file is what it said, and an unreadable one is an error, not the published copy.
#[tokio::test]
async fn a_corrupt_run_file_after_a_publication_is_not_replaced_by_the_copy() {
    let mut daemon = Daemon::new(&solo_state(), None);
    let run_file = daemon.run_questions_file(1, 1);
    let worktree = daemon.scenario(1, &format!("questions-hold {}", run_file.display()));
    daemon.start().await;
    let copy = daemon.questions_file(1, 1);
    wait_for("the published copy", || copy.exists()).await;

    std::fs::write(&run_file, [0xff_u8, 0xfe, 0x00]).unwrap();
    std::fs::write(worktree.join(".fake-continue"), "").unwrap();

    let state = daemon
        .state_where("task 1 to leave its run", |s| {
            s.find_task(&task(1))
                .is_some_and(|f| f.member.status() != TaskStatus::Running)
        })
        .await;
    daemon.stop().await.unwrap();
    let member = state.find_task(&task(1)).unwrap().member;
    assert_eq!(
        member.status(),
        TaskStatus::Failed,
        "the corrupt file did not fail the task"
    );
    assert!(
        member.open_question().is_none(),
        "a question was asked from the copy of an unreadable file"
    );
}

/// A run that rewrites its questions after the daemon published them: the human gets the final questions, not the first
/// publication, because a copy the human has not touched follows the run's last text.
#[tokio::test]
async fn a_publication_is_refreshed_with_the_final_run_questions() {
    let mut daemon = Daemon::new(&solo_state(), None);
    let run_file = daemon.run_questions_file(1, 1);
    let worktree = daemon.scenario(1, &format!("questions-hold {}", run_file.display()));
    daemon.start().await;
    let copy = daemon.questions_file(1, 1);
    wait_for("the published copy", || copy.exists()).await;

    std::fs::write(&run_file, "## 1. Which cache?\na) lru\nb) none\n").unwrap();
    std::fs::write(worktree.join(".fake-continue"), "").unwrap();
    daemon.status_is(1, TaskStatus::Questions).await;

    let text = std::fs::read_to_string(&copy).unwrap();
    daemon.stop().await.unwrap();
    assert!(
        text.contains("Which cache?"),
        "the copy is the first publication: {text}"
    );
    assert!(
        !text.contains("Which store?"),
        "the copy is the first publication: {text}"
    );
}

/// An open question left by the old daemon moves with its sidecars before the human saves an answer in records.
#[tokio::test]
async fn a_baseline_question_moves_at_start_and_a_later_human_save_resumes_the_task() {
    use agent_core::questions::Verdict;

    let mut daemon = daemon_with_a_baseline_question();
    let legacy = daemon.home.task_dir(&task(1));
    let original = std::fs::read_to_string(legacy.join("questions-1.md")).unwrap();
    let markers = [
        ("questions-1.asked.md", original.as_str()),
        ("questions-1.checked-since", "2026-01-01T00:00:00Z"),
        ("questions-1.run-judged", "2026-01-01T00:00:00Z"),
    ];
    for (name, text) in markers {
        std::fs::write(legacy.join(name), text).unwrap();
    }

    daemon.start().await;
    let records = daemon.home.records_dir(&task(1));
    let state = daemon
        .state_where("the baseline question path to move", |state| {
            state
                .find_task(&task(1))
                .is_some_and(|found| found.member.questions()[0].file().as_path() == records.join("questions-1.md"))
        })
        .await;
    assert_eq!(
        state.find_task(&task(1)).unwrap().member.status(),
        TaskStatus::Questions
    );
    for (name, text) in markers {
        assert_eq!(std::fs::read_to_string(records.join(name)).unwrap(), text);
        assert!(!legacy.join(name).exists(), "legacy sidecar {name} remains writable");
    }
    assert!(!legacy.join("questions-1.md").exists());
    let copy = records.join("questions-1.md");
    let mut file = QuestionsFile::parse(&std::fs::read_to_string(&copy).unwrap()).unwrap();
    file.set_verdict(nz(1), Some(Verdict::from_text("memory").unwrap().unwrap()))
        .unwrap();
    file.mark_answered();
    std::fs::write(&copy, file.render()).unwrap();

    daemon.status_is(1, TaskStatus::Done).await;
    assert!(daemon.recorded(1, ".fake-args").contains("memory"));
    daemon.stop().await.unwrap();
}

/// The old daemon already recorded the answer and queued the task: migration must run before the next prompt reads it.
#[tokio::test]
async fn a_queued_answered_baseline_question_is_migrated_before_the_next_run_starts() {
    use agent_core::questions::Verdict;
    use agent_core::state::AnsweredVia;

    let mut daemon = daemon_with_a_baseline_question();
    let legacy = daemon.home.task_dir(&task(1)).join("questions-1.md");
    let mut file = QuestionsFile::parse(&std::fs::read_to_string(&legacy).unwrap()).unwrap();
    file.set_verdict(nz(1), Some(Verdict::from_text("memory").unwrap().unwrap()))
        .unwrap();
    file.mark_answered();
    std::fs::write(&legacy, file.render()).unwrap();
    let mut state = daemon.state();
    let (_, mut member) = state.find_task_mut(&task(1)).unwrap();
    member
        .answer_question(nz(1), at(1), AnsweredVia::SavedFile, None)
        .unwrap();
    member.transition(TaskStatus::Queued).unwrap();
    std::fs::write(daemon.home.state_file(), state.to_json().unwrap()).unwrap();

    daemon.start().await;
    daemon.status_is(1, TaskStatus::Done).await;
    let state = daemon.state();
    let found = state.find_task(&task(1)).unwrap();
    assert_eq!(
        found.member.questions()[0].file().as_path(),
        daemon.questions_file(1, 1)
    );
    assert!(!legacy.exists());
    assert!(daemon.recorded(1, ".fake-args").contains("memory"));
    daemon.stop().await.unwrap();
}

/// Publication reports the exact storage operation that failed, rather than silently losing a question.
#[tokio::test]
async fn publication_reports_directory_read_and_marker_write_errors() {
    let (_dir, home) = temp_home();
    let task_id = sample_task();
    let records = home.records_dir(&task_id);
    std::fs::create_dir_all(records.parent().unwrap()).unwrap();
    std::fs::write(&records, "blocked").unwrap();
    let error = super::take_run_file(&home, &task_id, nz(1), "## 1. Q?\n", 0o600)
        .await
        .unwrap_err();
    assert!(matches!(error, RecordsError::Directory { .. }));

    std::fs::remove_file(&records).unwrap();
    std::fs::create_dir_all(home.questions_file(&task_id, nz(1))).unwrap();
    let error = super::take_run_file(&home, &task_id, nz(1), "## 1. Q?\n", 0o600)
        .await
        .unwrap_err();
    assert!(matches!(error, RecordsError::Read { path, .. } if path == home.questions_file(&task_id, nz(1))));

    std::fs::remove_dir(home.questions_file(&task_id, nz(1))).unwrap();
    let marker = home.questions_published_file(&task_id, nz(1));
    std::fs::create_dir(&marker).unwrap();
    let error = super::take_run_file(&home, &task_id, nz(1), "## 1. Q?\n", 0o600)
        .await
        .unwrap_err();
    assert!(matches!(error, RecordsError::Write { path, .. } if path == marker));
}

/// Cleanup refuses to hide an I/O failure: a directory masquerading as an unasked copy remains an explicit error.
#[tokio::test]
async fn clearing_a_directory_instead_of_an_unasked_copy_reports_remove_failure() {
    let (_dir, home) = temp_home();
    let task_id = sample_task();
    let path = home.questions_file(&task_id, nz(1));
    std::fs::create_dir_all(&path).unwrap();
    let error = super::clear_unasked_copy(&home, &task_id, nz(1)).await.unwrap_err();
    assert!(matches!(error, RecordsError::Remove { path: failed, .. } if failed == path));
}

/// A pre-existing protected copy wins over the legacy file, including its answer, when migration is retried.
#[tokio::test]
async fn baseline_migration_keeps_an_existing_record_and_the_legacy_source() {
    let (_dir, home) = temp_home();
    let task_id = sample_task();
    let source = home.run_questions_file(&task_id, nz(1));
    let record = home.questions_file(&task_id, nz(1));
    std::fs::create_dir_all(source.parent().unwrap()).unwrap();
    std::fs::create_dir_all(record.parent().unwrap()).unwrap();
    std::fs::write(&source, "legacy").unwrap();
    std::fs::write(&record, "human answer").unwrap();
    super::move_to_records(&home, &task_id, nz(1)).await.unwrap();
    assert_eq!(std::fs::read_to_string(record).unwrap(), "human answer");
    assert_eq!(std::fs::read_to_string(source).unwrap(), "legacy");
}

/// Invalid run text produces the parser cause and cannot create an apparently valid human copy.
#[tokio::test]
async fn an_invalid_human_copy_reports_its_parser_cause() {
    let daemon = Daemon::new(&solo_state(), None);
    let (owner, _sinks) = daemon.bare_owner().await;
    let error = super::human_copy("no question", &owner.parts.question_texts, &task(1)).unwrap_err();
    assert!(matches!(
        error,
        super::CopyError::Parse {
            source: agent_core::questions::ParseError::NoQuestions
        }
    ));
}

/// Relocation cannot invent a question number in the persisted state.
#[test]
fn relocating_a_missing_question_reports_the_question_number() {
    use agent_core::state::QuestionError;

    let mut state = solo_state();
    let (_, mut member) = state.find_task_mut(&task(1)).unwrap();
    let path = AbsolutePath::try_from("/tmp/example-record/questions-1.md".to_owned()).unwrap();
    assert!(
        matches!(member.relocate_question(nz(1), path), Err(QuestionError::NoSuchQuestions { number }) if number == nz(1))
    );
}

#[tokio::test]
async fn unusable_questions_release_watches_for_failure_and_send_back() {
    use crate::daemon::notice::Notice;

    for (bounces, expected) in [(0, TaskStatus::Failed), (1, TaskStatus::Queued)] {
        let daemon = with_bounces(&solo_state(), bounces);
        let (mut owner, _sinks) = daemon.bare_owner().await;
        std::fs::create_dir_all(daemon.home.records_dir(&task(1))).unwrap();
        std::fs::create_dir_all(daemon.home.task_dir(&task(1))).unwrap();
        owner.watch_task(&task(1));
        assert!(owner.watched.contains(&task(1)));
        let notice = Notice::QuestionsMissing {
            file: daemon.run_questions_file(1, 1),
            reason: "missing run question".to_owned(),
        };

        let (status, _) = owner
            .unusable_questions(&task(1), nz(1), "missing run question".to_owned(), notice)
            .unwrap();

        assert_eq!(status, expected);
        assert!(
            !owner.watched.contains(&task(1)),
            "unusable question retained its watches"
        );
    }
}

#[tokio::test]
async fn unusable_questions_after_an_accepted_plan_are_sent_back_from_a_fresh_count() {
    use crate::daemon::notice::Notice;

    // The stored count is at the limit of `bounces = 1`: only a plan accepted at `DONE` starts its count again.
    for (accepted, expected) in [(false, TaskStatus::Failed), (true, TaskStatus::Queued)] {
        let mut state = solo_state();
        {
            let (_, mut member) = state.find_task_mut(&task(1)).unwrap();
            member.send_back(PlanReason::Missing);
            if accepted {
                member.accept_plan();
            }
        }
        let daemon = with_bounces(&state, 1);
        let (mut owner, _sinks) = daemon.bare_owner().await;
        std::fs::create_dir_all(daemon.home.records_dir(&task(1))).unwrap();
        std::fs::create_dir_all(daemon.home.task_dir(&task(1))).unwrap();
        let notice = Notice::QuestionsMissing {
            file: daemon.run_questions_file(1, 1),
            reason: "missing run question".to_owned(),
        };

        let (status, retry_notice) = owner
            .unusable_questions(&task(1), nz(1), "missing run question".to_owned(), notice)
            .unwrap();

        assert_eq!(status, expected, "accepted plan: {accepted}");
        if accepted {
            assert!(retry_notice.is_none(), "a send-back raises no notice");
            let (_, member) = owner.member_mut(&task(1)).unwrap();
            assert_eq!(member.plan().map(agent_core::state::PlanKeeping::sent_back), Some(1));
        }
    }
}

#[tokio::test]
async fn a_missing_run_source_is_still_a_run_question_without_a_harness_marker() {
    use crate::daemon::owner::QuestionOrigin;

    let daemon = Daemon::new(&solo_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    write_copy(&daemon.home, &task(1), 1, false);

    assert_eq!(owner.questions_origin(&task(1)).await.unwrap(), QuestionOrigin::Run);
}

#[tokio::test]
async fn a_harness_marker_identifies_the_origin_despite_a_corrupt_run_file() {
    use crate::daemon::owner::QuestionOrigin;

    let daemon = Daemon::new(&solo_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    write_copy(&daemon.home, &task(1), 1, true);
    let run_file = daemon.run_questions_file(1, 1);
    std::fs::create_dir_all(run_file.parent().unwrap()).unwrap();
    std::fs::write(&run_file, [0xff_u8, 0xfe]).unwrap();

    let origin = owner.questions_origin(&task(1)).await.unwrap();
    assert_eq!(origin, QuestionOrigin::Harness);
    assert!(ask_task_one(&mut owner, origin).await);
    let text = std::fs::read_to_string(daemon.questions_file(1, 1)).unwrap();
    assert!(text.contains("agent answer"), "{text}");
    assert_eq!(std::fs::read(run_file).unwrap(), [0xff_u8, 0xfe]);
}

#[tokio::test]
async fn a_deleted_run_file_after_publication_fails_without_an_open_question() {
    let mut daemon = Daemon::new(&solo_state(), None);
    let run_file = daemon.run_questions_file(1, 1);
    let worktree = daemon.scenario(1, &format!("questions-hold {}", run_file.display()));
    daemon.start().await;
    let copy = daemon.questions_file(1, 1);
    wait_for("the published copy", || copy.exists()).await;
    std::fs::remove_file(&run_file).unwrap();
    std::fs::write(worktree.join(".fake-continue"), "").unwrap();

    let state = daemon
        .state_where("task 1 to leave its run", |state| {
            state
                .find_task(&task(1))
                .is_some_and(|found| found.member.status() != TaskStatus::Running)
        })
        .await;
    daemon.stop().await.unwrap();

    let member = state.find_task(&task(1)).unwrap().member;
    assert_eq!(member.status(), TaskStatus::Failed);
    assert!(member.open_question().is_none());
}

#[tokio::test]
async fn publication_retries_recover_after_a_marker_write_failure() {
    for final_text in ["## 1. First?\n", "## 1. Final?\n"] {
        let (_dir, home) = temp_home();
        let task = sample_task();
        super::ensure_records(&home, &task).await.unwrap();
        let marker = home.questions_published_file(&task, nz(1));
        std::fs::create_dir(&marker).unwrap();
        let first = super::take_run_file(&home, &task, nz(1), "## 1. First?\n", 0o600).await;
        assert!(matches!(first, Err(super::RecordsError::Write { path, .. }) if path == marker));
        assert!(!home.questions_file(&task, nz(1)).exists());
        std::fs::remove_dir(&marker).unwrap();

        super::take_run_file(&home, &task, nz(1), final_text, 0o600)
            .await
            .unwrap();

        assert_eq!(
            std::fs::read_to_string(home.questions_file(&task, nz(1))).unwrap(),
            final_text
        );
        assert_eq!(std::fs::read_to_string(marker).unwrap(), final_text);
    }
}

/// Returns the sorted file names present in `dir`.
fn record_entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[tokio::test]
async fn a_human_rename_save_during_a_refresh_is_kept() {
    use agent_core::log::LogEvent;
    use tracing::instrument::WithSubscriber;
    use tracing_subscriber::layer::SubscriberExt;

    let (_dir, home) = temp_home();
    let task_id = sample_task();
    let first = "## 1. First?\n";
    let second = "## 1. First?\n## 2. Second?\n";
    let human = "## 1. First?\n**Verdict:** a) yes\n";
    super::take_run_file(&home, &task_id, nz(1), first, 0o600)
        .await
        .unwrap();
    let copy = home.questions_file(&task_id, nz(1));
    let marker = home.questions_published_file(&task_id, nz(1));
    let last_published = std::fs::read(&marker).unwrap();

    let staged = super::stage_refresh(&copy, second, 0o600).await.unwrap();
    let human_tmp = home.records_dir(&task_id).join("human-save.tmp");
    std::fs::write(&human_tmp, human).unwrap();
    std::fs::rename(&human_tmp, &copy).unwrap();

    let logs = crate::daemon::owner::fixture::LogEvents::default();
    // Keep tracing-core out of its single-dispatcher fast path so a parallel test without a subscriber cannot cache
    // Interest::never() on swap_refresh's warning callsite while spawn_blocking is pending.
    let _multi_dispatch = tracing::Dispatch::new(tracing_subscriber::registry());
    let swap = super::swap_refresh(staged, &copy, &last_published)
        .with_subscriber(tracing_subscriber::registry().with(logs.clone()))
        .await
        .unwrap();

    assert_eq!(swap, super::Swap::KeptHumanSave);
    assert_eq!(std::fs::read_to_string(&copy).unwrap(), human);
    assert_eq!(
        record_entries(&home.records_dir(&task_id)),
        vec!["questions-1.md", "questions-1.published.md"]
    );
    let warnings = logs.named(LogEvent::QuestionsFileInvalid.as_str());
    assert_eq!(warnings.len(), 1, "expected one warning, got {warnings:?}");
    assert_eq!(
        warnings[0].get("path").map(String::as_str),
        Some(copy.display().to_string().as_str())
    );
}

#[tokio::test]
async fn an_in_place_human_save_during_a_refresh_is_kept() {
    use std::io::Write;

    use agent_core::log::LogEvent;
    use tracing::instrument::WithSubscriber;
    use tracing_subscriber::layer::SubscriberExt;

    let (_dir, home) = temp_home();
    let task_id = sample_task();
    let first = "## 1. First?\n";
    let second = "## 1. First?\n## 2. Second?\n";
    let human = "## 1. First?\n**Verdict:** a) yes\n";
    super::take_run_file(&home, &task_id, nz(1), first, 0o600)
        .await
        .unwrap();
    let copy = home.questions_file(&task_id, nz(1));
    let marker = home.questions_published_file(&task_id, nz(1));
    let last_published = std::fs::read(&marker).unwrap();

    let staged = super::stage_refresh(&copy, second, 0o600).await.unwrap();
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(&copy)
        .unwrap();
    file.write_all(human.as_bytes()).unwrap();
    drop(file);

    let logs = crate::daemon::owner::fixture::LogEvents::default();
    // Keep tracing-core out of its single-dispatcher fast path so a parallel test without a subscriber cannot cache
    // Interest::never() on swap_refresh's warning callsite while spawn_blocking is pending.
    let _multi_dispatch = tracing::Dispatch::new(tracing_subscriber::registry());
    let swap = super::swap_refresh(staged, &copy, &last_published)
        .with_subscriber(tracing_subscriber::registry().with(logs.clone()))
        .await
        .unwrap();

    assert_eq!(swap, super::Swap::KeptHumanSave);
    assert_eq!(std::fs::read_to_string(&copy).unwrap(), human);
    assert_eq!(
        record_entries(&home.records_dir(&task_id)),
        vec!["questions-1.md", "questions-1.published.md"]
    );
    let warnings = logs.named(LogEvent::QuestionsFileInvalid.as_str());
    assert_eq!(warnings.len(), 1, "expected one warning, got {warnings:?}");
    assert_eq!(
        warnings[0].get("path").map(String::as_str),
        Some(copy.display().to_string().as_str())
    );
}

#[tokio::test]
async fn a_refresh_with_no_save_meanwhile_puts_the_run_s_text_in_the_copy() {
    let first = "## 1. First?\n";
    let second = "## 1. First?\n## 2. Second?\n";

    // Direct stage_refresh + swap_refresh returns Swap::Refreshed and leaves no temporary file.
    let (_dir, home) = temp_home();
    let task_id = sample_task();
    super::take_run_file(&home, &task_id, nz(1), first, 0o600)
        .await
        .unwrap();
    let copy = home.questions_file(&task_id, nz(1));
    let marker = home.questions_published_file(&task_id, nz(1));
    let last_published = std::fs::read(&marker).unwrap();

    let staged = super::stage_refresh(&copy, second, 0o600).await.unwrap();
    let swap = super::swap_refresh(staged, &copy, &last_published).await.unwrap();

    assert_eq!(swap, super::Swap::Refreshed);
    assert_eq!(std::fs::read_to_string(&copy).unwrap(), second);
    assert_eq!(
        record_entries(&home.records_dir(&task_id)),
        vec!["questions-1.md", "questions-1.published.md"]
    );

    // End-to-end take_run_file refresh updates both the copy and the published marker, with no temporary file left.
    let (_dir2, home2) = temp_home();
    super::take_run_file(&home2, &task_id, nz(1), first, 0o600)
        .await
        .unwrap();
    super::take_run_file(&home2, &task_id, nz(1), second, 0o600)
        .await
        .unwrap();

    assert_eq!(
        std::fs::read_to_string(home2.questions_file(&task_id, nz(1))).unwrap(),
        second
    );
    assert_eq!(
        std::fs::read_to_string(home2.questions_published_file(&task_id, nz(1))).unwrap(),
        second
    );
    assert_eq!(
        record_entries(&home2.records_dir(&task_id)),
        vec!["questions-1.md", "questions-1.published.md"]
    );
}

#[tokio::test]
async fn swap_refresh_restores_copy_and_removes_temp_file_when_read_fails() {
    let (_dir, home) = temp_home();
    let task_id = sample_task();
    let first = "## 1. First?\n";
    let second = "## 1. First?\n## 2. Second?\n";
    super::take_run_file(&home, &task_id, nz(1), first, 0o600)
        .await
        .unwrap();
    let copy = home.questions_file(&task_id, nz(1));
    let marker = home.questions_published_file(&task_id, nz(1));
    let last_published = std::fs::read(&marker).unwrap();

    let staged = super::stage_refresh(&copy, second, 0o600).await.unwrap();
    // Replacing the copy with a directory makes `RENAME_EXCHANGE` succeed and the following read fail with EISDIR.
    std::fs::remove_file(&copy).unwrap();
    std::fs::create_dir(&copy).unwrap();

    let err = super::swap_refresh(staged, &copy, &last_published).await.unwrap_err();

    assert!(matches!(err, RecordsError::Read { .. }), "got {err:?}");
    assert!(
        copy.is_dir(),
        "original entry at copy path must be restored after read failure"
    );
    assert_eq!(
        record_entries(&home.records_dir(&task_id)),
        vec!["questions-1.md", "questions-1.published.md"]
    );
}

#[tokio::test]
async fn swap_refresh_exchange_failure_reports_write_error_and_removes_temp_file() {
    let (_dir, home) = temp_home();
    let task_id = sample_task();
    let first = "## 1. First?\n";
    let second = "## 1. First?\n## 2. Second?\n";
    super::take_run_file(&home, &task_id, nz(1), first, 0o600)
        .await
        .unwrap();
    let copy = home.questions_file(&task_id, nz(1));
    let marker = home.questions_published_file(&task_id, nz(1));
    let last_published = std::fs::read(&marker).unwrap();

    let staged = super::stage_refresh(&copy, second, 0o600).await.unwrap();
    std::fs::remove_file(&copy).unwrap();

    let err = super::swap_refresh(staged, &copy, &last_published).await.unwrap_err();

    assert!(
        matches!(&err, RecordsError::Write { path, .. } if *path == copy),
        "expected RecordsError::Write for {copy:?}, got {err:?}"
    );
    assert_eq!(
        record_entries(&home.records_dir(&task_id)),
        vec!["questions-1.published.md"]
    );
}

#[tokio::test]
async fn a_human_save_during_refresh_leaves_the_published_marker_unchanged() {
    let (_dir, home) = temp_home();
    let task_id = sample_task();
    let first = "## 1. First?\n";
    let second = "## 1. First?\n## 2. Second?\n";
    let human = "## 1. First?\n**Verdict:** a) yes\n";
    super::take_run_file(&home, &task_id, nz(1), first, 0o600)
        .await
        .unwrap();
    let copy = home.questions_file(&task_id, nz(1));
    let marker = home.questions_published_file(&task_id, nz(1));
    let last_published = std::fs::read(&marker).unwrap();

    let staged = super::stage_refresh(&copy, second, 0o600).await.unwrap();
    let human_tmp = home.records_dir(&task_id).join("human-save.tmp");
    std::fs::write(&human_tmp, human).unwrap();
    std::fs::rename(&human_tmp, &copy).unwrap();

    let swap = super::finish_refresh(staged, &copy, &marker, &last_published, second, 0o600)
        .await
        .unwrap();

    assert_eq!(swap, super::Swap::KeptHumanSave);
    assert_eq!(std::fs::read_to_string(&copy).unwrap(), human);
    assert_eq!(std::fs::read_to_string(&marker).unwrap(), first);
    assert_eq!(
        record_entries(&home.records_dir(&task_id)),
        vec!["questions-1.md", "questions-1.published.md"]
    );
}

/// The published question of #865: the daemon's copy and its publication marker, then the human's answer saved over the
/// copy while the run still went on.
fn write_answered_publication(home: &Home, task: &TaskId) -> String {
    let published = "## 1. Split?\na) yes\n\n**Verdict:**\n";
    std::fs::create_dir_all(home.records_dir(task)).unwrap();
    std::fs::write(home.questions_published_file(task, nz(1)), published).unwrap();
    let answered = "## 1. Split?\na) yes\n\n**Verdict:** a)\n\n**ANSWERED**\n".to_owned();
    std::fs::write(home.questions_file(task, nz(1)), &answered).unwrap();
    answered
}

/// #865: a run that ends without asking its published questions must not take the human's answer with it.
#[tokio::test]
async fn a_copy_the_human_answered_after_its_publication_is_kept_for_the_next_run() {
    let (_dir, home) = temp_home();
    let task = sample_task();
    let answered = write_answered_publication(&home, &task);

    super::clear_unasked_copy(&home, &task, nz(1)).await.unwrap();

    assert_eq!(
        std::fs::read_to_string(home.questions_file(&task, nz(1))).unwrap(),
        answered,
        "the human's answer was removed from the records"
    );
}

/// #865: the next run publishing the same questions again keeps the answer the clearing kept.
#[tokio::test]
async fn the_next_run_publishing_the_same_questions_keeps_the_kept_answer() {
    let (_dir, home) = temp_home();
    let task = sample_task();
    let answered = write_answered_publication(&home, &task);

    super::clear_unasked_copy(&home, &task, nz(1)).await.unwrap();
    super::take_run_file(&home, &task, nz(1), "## 1. Split?\na) yes\n\n**Verdict:**\n", 0o600)
        .await
        .unwrap();

    assert_eq!(
        std::fs::read_to_string(home.questions_file(&task, nz(1))).unwrap(),
        answered,
        "the next run's publication replaced the human's answer"
    );
}

/// A copy still equal to its publication is the daemon's own and is cleared before the next run, as before #865.
#[tokio::test]
async fn a_copy_equal_to_its_publication_is_cleared_from_the_records() {
    let (_dir, home) = temp_home();
    let task = sample_task();
    let published = "## 1. Split?\na) yes\n\n**Verdict:**\n";
    std::fs::create_dir_all(home.records_dir(&task)).unwrap();
    std::fs::write(home.questions_published_file(&task, nz(1)), published).unwrap();
    std::fs::write(home.questions_file(&task, nz(1)), published).unwrap();

    super::clear_unasked_copy(&home, &task, nz(1)).await.unwrap();

    assert!(
        !home.questions_file(&task, nz(1)).exists(),
        "the daemon's untouched copy is still in the records"
    );
}

/// A publication marker that cannot be read is reported, not taken for a copy the human never changed.
#[tokio::test]
async fn clearing_with_an_unreadable_publication_marker_reports_the_read_failure() {
    let (_dir, home) = temp_home();
    let task = sample_task();
    write_copy(&home, &task, 1, false);
    let marker = home.questions_published_file(&task, nz(1));
    std::fs::create_dir(&marker).unwrap();

    let error = super::clear_unasked_copy(&home, &task, nz(1)).await.unwrap_err();

    assert!(matches!(error, RecordsError::Read { path, .. } if path == marker));
    assert!(
        home.questions_file(&task, nz(1)).exists(),
        "the copy was removed although the marker could not be read"
    );
}
