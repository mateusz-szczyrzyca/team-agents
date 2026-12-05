//! Unit and daemon tests for setting aside stray questions files before the harness writes its own.

use std::num::NonZeroU32;

use agent_core::config::AbsolutePath;
use agent_core::ids::{ItemId, TaskId};
use agent_core::questions::QuestionsFile;
use agent_core::state::PlanReason;
use agent_runtime::store::Home;

use super::super::fixture::Daemon;
use super::super::plan::PlanQuestion;
use super::{SetAside, set_aside_stray};
use crate::fixtures::{solo_state, task};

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
