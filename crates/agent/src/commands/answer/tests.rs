//! File validation completes before any answer can be sent.
use super::*;
use crate::fixtures::task;
use agent_core::decide::checks::Subject;
use agent_core::questions::{Entry, Verdict};

fn grouped() -> QuestionsFile {
    QuestionsFile::new(
        "Checks [checks:v1]",
        (1..=2)
            .map(|number| {
                Entry::new(NonZeroU32::new(number).unwrap(), "Edited tests")
                    .unwrap()
                    .with_check_subjects(&[Subject::Path("tests/żółw.rs".parse().unwrap())])
                    .recommend("refuse")
                    .unwrap()
            })
            .collect(),
    )
    .unwrap()
}

#[tokio::test]
async fn checks_file_requires_every_explicit_verdict_before_delivery() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("answers.md");
    for invalid in ["ok", "", "yes", "allow except tests/unknown.rs"] {
        let mut file = grouped();
        file.set_verdict(NonZeroU32::MIN, Verdict::from_text("allow").unwrap())
            .unwrap();
        file.set_verdict(NonZeroU32::new(2).unwrap(), Verdict::from_text(invalid).unwrap())
            .unwrap();
        std::fs::write(&path, file.render()).unwrap();
        let error = answers_in(&path, &task(1)).await.expect_err(invalid);
        match &error {
            AnswerError::InvalidChecks { source, .. } => {
                assert_eq!(source.problems.len(), 1);
                assert_eq!(source.problems[0].0.get(), 2);
            }
            other => panic!("unexpected error: {other:?}"),
        }
        let message = error.to_string();
        for required in ["question 2", "allow", "refuse", "allow except"] {
            assert!(message.contains(required), "{message}");
        }
    }
    for verdict in ["allow", "refuse", "allow except tests/żółw.rs"] {
        let mut file = grouped();
        for number in [NonZeroU32::MIN, NonZeroU32::new(2).unwrap()] {
            file.set_verdict(number, Verdict::from_text(verdict).unwrap()).unwrap();
        }
        std::fs::write(&path, file.render()).unwrap();
        assert_eq!(answers_in(&path, &task(1)).await.unwrap().as_slice().len(), 2);
    }
}

#[tokio::test]
async fn legacy_questions_still_send_ok_and_partial_own_answers() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("old.md");
    let mut file = QuestionsFile::new(
        "Old checks",
        vec![
            Entry::new(NonZeroU32::MIN, "Old question")
                .unwrap()
                .recommend("refuse")
                .unwrap(),
        ],
    )
    .unwrap();
    file.set_verdict(NonZeroU32::MIN, Verdict::from_text("ok").unwrap())
        .unwrap();
    std::fs::write(&path, file.render()).unwrap();
    let list = answers_in(&path, &task(1)).await.unwrap();
    assert_eq!(list.as_slice()[0].verdict, Verdict::Accept);
}

/// A member stopped for `cause`, with question 1 asked of it.
fn stopped_with_question(cause: agent_core::state::StopCause) -> Member {
    use crate::fixtures::{at, member, normal};
    use agent_core::state::{IdleCause, Question};

    let mut stopped = member(2, normal("claude-1"));
    stopped.transition(TaskStatus::Stopped).unwrap();
    stopped.set_idle(Some(IdleCause::Stopped(cause)));
    stopped
        .ask_question(Question::new(
            NonZeroU32::new(1).unwrap(),
            "/example/records/task-2/questions-1.md".parse().unwrap(),
            at(20),
        ))
        .unwrap();
    stopped
}

/// #1314: the harness asks a member it stopped for its round whether it gets one more session; `agent answer` takes the
/// answers of that open question as the daemon does, not only those of a member in `questions`.
#[test]
fn the_open_round_overdue_question_of_a_stopped_member_is_answerable() {
    let stopped = stopped_with_question(agent_core::state::StopCause::RoundOverdue);
    let open = asked(&stopped).expect("the round overdue question is open");
    assert_eq!(open.number, NonZeroU32::new(1).unwrap());
    assert_eq!(
        open.file,
        std::path::PathBuf::from("/example/records/task-2/questions-1.md")
    );
}

/// A round overdue question already answered asks nothing more: the member's status is returned.
#[test]
fn an_answered_round_overdue_question_is_not_answerable_again() {
    use crate::fixtures::at;
    let mut stopped = stopped_with_question(agent_core::state::StopCause::RoundOverdue);
    stopped
        .answer_question(
            NonZeroU32::new(1).unwrap(),
            at(30),
            agent_core::state::AnsweredVia::SavedFile,
            None,
        )
        .unwrap();
    assert_eq!(asked(&stopped).err(), Some(TaskStatus::Stopped));
}

/// A member stopped for another cause asks nothing of the human, even with a question on record.
#[test]
fn a_member_stopped_by_the_human_is_not_answerable() {
    let stopped = stopped_with_question(agent_core::state::StopCause::Human);
    assert_eq!(asked(&stopped).err(), Some(TaskStatus::Stopped));
}

fn produced_list_file(valid: bool) -> QuestionsFile {
    let body = if valid {
        "Follow-up list.\n\na) Start it with the recommended agents (inv-lead claude-1).\nrun: <agent> ... — Start it with these agents instead.\nb) Do not start it; the list stays in the repository."
    } else {
        "The produced task list failed its check.\n\nb) Do not start it; the list stays in the repository."
    };
    let entry = Entry::new(
        NonZeroU32::MIN,
        "Item 1.1 (pull request 1) of team team-1 produced task list `tasks/follow-up.md`: start it as a new team?",
    )
    .unwrap()
    .with_body(body)
    .unwrap()
    .recommend(if valid { "a) — start it." } else { "b) — dismiss." })
    .unwrap();
    QuestionsFile::new("Questions — task-1", vec![entry]).unwrap()
}

#[tokio::test]
async fn produced_list_file_refuses_unreadable_verdicts_and_a_on_broken_question() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("produced.md");

    for invalid in ["ok", "maybe", "run:"] {
        let mut file = produced_list_file(true);
        file.set_verdict(NonZeroU32::MIN, Verdict::from_text(invalid).unwrap())
            .unwrap();
        std::fs::write(&path, file.render()).unwrap();
        let error = answers_in(&path, &task(1)).await.expect_err(invalid);
        assert!(
            matches!(&error, AnswerError::InvalidAcceptance { source, .. } if source.problems.len() == 1 && source.problems[0].0.get() == 1),
            "expected InvalidAcceptance for {invalid:?}, got {error:?}"
        );
    }

    for valid in ["a", "run: claude-1 inv-lead", "b"] {
        let mut file = produced_list_file(true);
        file.set_verdict(NonZeroU32::MIN, Verdict::from_text(valid).unwrap())
            .unwrap();
        std::fs::write(&path, file.render()).unwrap();
        assert_eq!(answers_in(&path, &task(1)).await.unwrap().as_slice().len(), 1);
    }

    for invalid_broken in ["a", "run: claude-1", "maybe"] {
        let mut file = produced_list_file(false);
        file.set_verdict(NonZeroU32::MIN, Verdict::from_text(invalid_broken).unwrap())
            .unwrap();
        std::fs::write(&path, file.render()).unwrap();
        let error = answers_in(&path, &task(1)).await.expect_err(invalid_broken);
        assert!(
            matches!(&error, AnswerError::InvalidAcceptance { source, .. } if source.problems.len() == 1),
            "expected InvalidAcceptance for broken {invalid_broken:?}, got {error:?}"
        );
    }

    let mut broken_ok = produced_list_file(false);
    broken_ok
        .set_verdict(NonZeroU32::MIN, Verdict::from_text("b").unwrap())
        .unwrap();
    std::fs::write(&path, broken_ok.render()).unwrap();
    assert_eq!(answers_in(&path, &task(1)).await.unwrap().as_slice().len(), 1);
}
