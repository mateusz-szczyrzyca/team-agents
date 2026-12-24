//! Questions: a questions file a task asked the human to answer, and whether it was answered.
//!
//! The questions and the answers are in the file ([`crate::questions`]); the state records that it was asked and
//! answered, when, and through which channel.

use std::num::NonZeroU32;

use serde::{Deserialize, Serialize};

use super::strict::{checked, strict_enum};
use super::values::Timestamp;
use crate::config::AbsolutePath;
use crate::decide::control::DecidedBy;

/// One questions file of a task: `questions-<number>.md`, asked at a time, still open or answered.
///
/// Made by [`Question::new`] and answered by [`Question::answer`] (through
/// [`Member::answer_question`](super::Member::answer_question)), so an answer is never earlier than the question;
/// reading a state checks that too.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Question {
    /// The number of the questions, counted from 1 for each task: the number in the file's name.
    number: NonZeroU32,
    /// The questions file.
    file: AbsolutePath,
    /// When the questions were put to the human.
    asked_at: Timestamp,
    /// Whether the questions have been answered.
    state: QuestionState,
}

/// How a [`Question`] is read; see [`checked!`].
#[derive(Deserialize)]
#[serde(remote = "Question", deny_unknown_fields)]
struct QuestionWire {
    /// See [`Question`].
    number: NonZeroU32,
    /// See [`Question`].
    file: AbsolutePath,
    /// See [`Question`].
    asked_at: Timestamp,
    /// See [`Question`].
    state: QuestionState,
}

checked!(Question, QuestionWire, |question: &Question| match &question.state {
    QuestionState::Answered { at, .. } => check_answer(question.number, question.asked_at, *at),
    QuestionState::Open => Ok(()),
});

/// Whether the questions of a [`Question`] were answered.
///
/// Deserialization refuses fields that the variant does not have.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum QuestionState {
    /// The questions have not been answered yet.
    Open,
    /// The questions were answered.
    Answered {
        /// When the answers arrived.
        at: Timestamp,
        /// Through which channel they arrived.
        via: AnsweredVia,
        /// Who answered; `None` is the human.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by: Option<DecidedBy>,
    },
}

/// How a [`QuestionState`] is read; see [`strict_enum!`].
#[derive(Deserialize)]
#[serde(
    remote = "QuestionState",
    tag = "status",
    rename_all = "snake_case",
    deny_unknown_fields
)]
enum QuestionStateWire {
    /// See [`QuestionState::Open`].
    Open,
    /// See [`QuestionState::Answered`].
    Answered {
        /// See [`QuestionState::Answered`].
        at: Timestamp,
        /// See [`QuestionState::Answered`].
        via: AnsweredVia,
        /// See [`QuestionState::Answered`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by: Option<DecidedBy>,
    },
}

strict_enum!(QuestionState, QuestionStateWire, |state: &QuestionState| match state {
    QuestionState::Answered { by: None, .. } => &["by"],
    QuestionState::Open | QuestionState::Answered { by: Some(_), .. } => &[],
});

/// The channel an answer came through.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnsweredVia {
    /// `agent answer`, in the editor or with `--file`.
    Command,
    /// The file was saved with the `**ANSWERED**` marker.
    SavedFile,
    /// The dashboard's form.
    Dashboard,
}

/// An answer that is earlier than its question.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the answer at {answered_at} is earlier than questions number {number}, asked at {asked_at}")]
pub struct AnswerBeforeQuestion {
    /// The number of the questions.
    pub number: NonZeroU32,
    /// When the questions were asked.
    pub asked_at: Timestamp,
    /// The refused time of the answer.
    pub answered_at: Timestamp,
}

impl Question {
    /// Points the question at `file`, where its questions file now is: the daemon moves the file of an earlier version
    /// into the records. The number, the time asked and the answer state are kept.
    pub fn relocate(&mut self, file: AbsolutePath) {
        self.file = file;
    }

    /// Questions that have just been asked.
    #[must_use]
    pub const fn new(number: NonZeroU32, file: AbsolutePath, asked_at: Timestamp) -> Self {
        Self {
            number,
            file,
            asked_at,
            state: QuestionState::Open,
        }
    }

    getter!("The number of the questions, counted from 1 for each task.", pub const fn number(&self) -> NonZeroU32 = self.number);

    getter!("The questions file.", pub const fn file(&self) -> &AbsolutePath = &self.file);

    getter!("When the questions were put to the human.", pub const fn asked_at(&self) -> Timestamp = self.asked_at);

    getter!("Whether the questions have been answered.", pub const fn state(&self) -> &QuestionState = &self.state);

    getter!("Whether the questions have not been answered yet.", pub const fn is_open(&self) -> bool = matches!(self.state, QuestionState::Open));

    /// Records the answer, given by `by` (`None` is the human).
    ///
    /// # Errors
    /// [`AnswerBeforeQuestion`] when `at` is earlier than the time the questions were asked.
    pub fn answer(
        &mut self,
        at: Timestamp,
        via: AnsweredVia,
        by: Option<DecidedBy>,
    ) -> Result<(), AnswerBeforeQuestion> {
        check_answer(self.number, self.asked_at, at)?;
        let by = by.filter(|decider| !matches!(decider, DecidedBy::Human));
        self.state = QuestionState::Answered { at, via, by };
        Ok(())
    }
}

/// Checks that questions of `number`, asked at `asked_at`, may be answered at `answered_at`.
fn check_answer(number: NonZeroU32, asked_at: Timestamp, answered_at: Timestamp) -> Result<(), AnswerBeforeQuestion> {
    if answered_at < asked_at {
        return Err(AnswerBeforeQuestion {
            number,
            asked_at,
            answered_at,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::decide::control::DecidedBy;
    use crate::state::fixtures::{assert_refused, at, nz, path};

    #[test]
    fn relocating_a_question_moves_its_file_and_keeps_the_rest() {
        let mut question = asked();

        question.relocate(path("/home/u/agents/records/task-1/questions-1.md"));

        assert_eq!(question.file(), &path("/home/u/agents/records/task-1/questions-1.md"));
        assert_eq!(question.number(), nz(1));
        assert_eq!(question.asked_at(), at(5));
        assert!(question.is_open());
    }

    /// Questions number 1 asked at 5 seconds.
    fn asked() -> Question {
        Question::new(nz(1), path("/home/u/agents/tasks/task-1/questions-1.md"), at(5))
    }

    #[test]
    fn new_questions_are_open_and_have_what_they_were_given() {
        let question = asked();

        assert_eq!(question.number(), nz(1));
        assert_eq!(
            question.file().as_path().to_str(),
            Some("/home/u/agents/tasks/task-1/questions-1.md")
        );
        assert_eq!(question.asked_at(), at(5));
        assert_eq!(question.state(), &QuestionState::Open);
        assert!(question.is_open());
    }

    #[test]
    fn answering_records_when_and_how() {
        let mut question = asked();

        question.answer(at(60), AnsweredVia::SavedFile, None).unwrap();

        assert_eq!(
            question.state(),
            &QuestionState::Answered {
                at: at(60),
                via: AnsweredVia::SavedFile,
                by: None
            }
        );
        assert!(!question.is_open());
    }

    #[test]
    fn an_answer_at_the_moment_of_the_question_is_allowed() {
        let mut question = asked();

        question.answer(at(5), AnsweredVia::Command, None).unwrap();

        assert!(!question.is_open());
    }

    #[test]
    fn an_answer_before_the_question_is_refused_and_the_question_stays_open() {
        let mut question = asked();

        let err = question.answer(at(4), AnsweredVia::Dashboard, None).unwrap_err();

        assert_eq!(
            err,
            AnswerBeforeQuestion {
                number: nz(1),
                asked_at: at(5),
                answered_at: at(4)
            }
        );
        assert!(question.is_open());
    }

    #[test]
    fn the_channels_have_their_texts() {
        for (via, text) in [
            (AnsweredVia::Command, "command"),
            (AnsweredVia::SavedFile, "saved_file"),
            (AnsweredVia::Dashboard, "dashboard"),
        ] {
            assert_eq!(serde_json::to_value(via).unwrap(), json!(text));
            assert_eq!(serde_json::from_value::<AnsweredVia>(json!(text)).unwrap(), via);
        }
        assert_refused::<AnsweredVia>(&json!("telepathy"));
    }

    #[test]
    fn open_and_answered_questions_round_trip_through_json() {
        let open = asked();
        let mut answered = asked();
        answered.answer(at(60), AnsweredVia::Command, None).unwrap();

        assert_eq!(
            serde_json::to_value(&open).unwrap(),
            json!({
                "number": 1,
                "file": "/home/u/agents/tasks/task-1/questions-1.md",
                "asked_at": "2026-11-11T19:15:05Z",
                "state": {"status": "open"}
            })
        );
        assert_eq!(
            serde_json::to_value(&answered).unwrap()["state"],
            json!({"status": "answered", "at": "2026-11-11T19:16:00Z", "via": "command"})
        );
        for question in [open, answered] {
            let value = serde_json::to_value(&question).unwrap();
            assert_eq!(serde_json::from_value::<Question>(value).unwrap(), question);
        }
    }

    #[test]
    fn answering_with_the_human_decider_stores_no_decider() {
        let mut question = asked();

        question
            .answer(at(60), AnsweredVia::Command, Some(DecidedBy::Human))
            .unwrap();

        assert_eq!(
            question.state(),
            &QuestionState::Answered {
                at: at(60),
                via: AnsweredVia::Command,
                by: None,
            }
        );
    }

    #[test]
    fn an_answered_question_with_a_supervisor_decider_round_trips_through_json() {
        let mut question = asked();
        let decider = DecidedBy::Supervisor {
            name: "alpha".parse().unwrap(),
        };
        question
            .answer(at(60), AnsweredVia::Command, Some(decider.clone()))
            .unwrap();

        let value = serde_json::to_value(&question).unwrap();

        assert_eq!(
            value["state"],
            json!({
                "status": "answered",
                "at": "2026-11-11T19:16:00Z",
                "via": "command",
                "by": {"kind": "supervisor", "name": "alpha"}
            })
        );
        assert_eq!(
            serde_json::from_value::<Question>(value).unwrap(),
            question,
            "a question answered by a supervisor loads again through the strict wire check"
        );
        assert_eq!(
            question.state(),
            &QuestionState::Answered {
                at: at(60),
                via: AnsweredVia::Command,
                by: Some(decider),
            }
        );
    }

    #[test]
    fn questions_answered_before_they_were_asked_are_refused_when_read() {
        let value = json!({
            "number": 1,
            "file": "/f/questions-1.md",
            "asked_at": "2026-11-11T19:15:05Z",
            "state": {"status": "answered", "at": "2026-11-11T19:15:04Z", "via": "command"}
        });

        assert_refused::<Question>(&value);
    }

    #[test]
    fn questions_with_round_zero_a_relative_file_or_an_unknown_field_are_refused() {
        let good =
            json!({"number": 1, "file": "/f/q.md", "asked_at": "2026-11-11T19:15:05Z", "state": {"status": "open"}});
        serde_json::from_value::<Question>(good.clone()).unwrap();
        for (key, bad) in [
            ("number", json!(0)),
            ("number", json!(-1)),
            ("file", json!("questions-1.md")),
            ("file", json!("")),
            ("extra", json!(true)),
        ] {
            let mut value = good.clone();
            value[key] = bad;

            assert_refused::<Question>(&value.clone());
        }
    }
}
