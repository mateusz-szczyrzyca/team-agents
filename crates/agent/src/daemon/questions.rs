//! The questions file of a task: read and checked before the human is asked, given its instructions, answered, and
//! turned into what the task is told when it goes on.
//!
//! The functions here are pure but for [`read`]: the owner reads and writes the files, these decide what is in them.

use std::cell::RefCell;
use std::io;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::string::FromUtf8Error;

use crate::daemon::notice::{NoticeContext, NoticeKind, layout_notification};
use agent_core::ids::TaskId;
use agent_core::prompt::{QuestionsPrompt, Variables, VariablesError};
use agent_core::protocol::{AnswerList, Failure, FailureKind};
use agent_core::questions::{AnswerProblem, ExpandError, MAX_QUESTIONS_BYTES, ParseError, QuestionsFile};
use agent_runtime::notify::{InvalidNotification, Notification};
use agent_runtime::questions_prompts::{QuestionsPrompts, RenderQuestionsTextError};
use agent_runtime::text_file::{TextFileError, read_text_file};

/// Why a questions file cannot be put to the human.
#[derive(Debug, thiserror::Error)]
pub(crate) enum QuestionsProblem {
    /// The file cannot be read: most likely the agent did not write it.
    #[error("the questions file {path:?} cannot be read: the agent has to write it before it ends its turn")]
    Read {
        /// The file.
        path: PathBuf,
        /// What the operating system said.
        source: io::Error,
    },
    /// The file is longer than the limit.
    #[error("the questions file {path:?} is longer than {MAX_QUESTIONS_BYTES} bytes")]
    TooLarge {
        /// The file.
        path: PathBuf,
    },
    /// The file is not UTF-8 text.
    #[error("the questions file {path:?} is not UTF-8 text")]
    NotUtf8 {
        /// The file.
        path: PathBuf,
        /// Where the text stops being UTF-8.
        source: FromUtf8Error,
    },
    /// The file is not in the format of a questions file.
    #[error("the questions file {path:?} is not in the format of a questions file")]
    Format {
        /// The file.
        path: PathBuf,
        /// What is wrong with it, with its line.
        source: ParseError,
    },
}

/// A questions file as it is on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Loaded {
    /// The questions and what the human wrote.
    pub(super) file: QuestionsFile,
    /// The permission bits of the file, to give the file that replaces it.
    pub(super) mode: u32,
    /// The bounded raw UTF-8 text read from disk.
    pub(super) text: String,
}

/// The permission bits of a mode: what `chmod` takes, without the type of the file.
const PERMISSION_BITS: u32 = 0o7777;

/// Reads and parses the questions file at `path`.
///
/// # Errors
/// [`QuestionsProblem`].
pub(super) async fn read(path: &Path) -> Result<Loaded, QuestionsProblem> {
    let owned = || path.to_path_buf();
    let file = read_text_file(path, MAX_QUESTIONS_BYTES)
        .await
        .map_err(|error| match error {
            TextFileError::Read(source) => QuestionsProblem::Read { path: owned(), source },
            TextFileError::TooLarge { .. } => QuestionsProblem::TooLarge { path: owned() },
            TextFileError::NotUtf8(source) => QuestionsProblem::NotUtf8 { path: owned(), source },
        })?
        // No file at all is the most likely fault: the agent ended its turn without writing it.
        .ok_or_else(|| QuestionsProblem::Read {
            path: owned(),
            source: io::Error::from(io::ErrorKind::NotFound),
        })?;
    let parsed =
        QuestionsFile::parse(&file.text).map_err(|source| QuestionsProblem::Format { path: owned(), source })?;
    Ok(Loaded {
        file: parsed,
        mode: file.mode & PERMISSION_BITS,
        text: file.text,
    })
}

/// Why answers cannot be put into a questions file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Refusal {
    /// The answers name questions the file does not have.
    UnknownQuestions {
        /// The numbers, in the order of the answers.
        numbers: Vec<NonZeroU32>,
    },
    /// Some questions cannot be answered from the verdicts they would have.
    Incomplete {
        /// The questions and what is wrong with each, in file order.
        problems: Vec<(NonZeroU32, AnswerProblem)>,
    },
}

/// `file` with the verdicts of `answers`, marked answered; `file` is not changed.
///
/// The verdicts the file already has for questions the answers do not mention stay.
///
/// # Errors
/// [`Refusal::UnknownQuestions`] when an answer names a question the file does not have;
/// [`Refusal::Incomplete`] when a question would be left without a verdict, or with `ok` and no recommendation.
pub(super) fn apply(file: &QuestionsFile, answers: &AnswerList) -> Result<QuestionsFile, Refusal> {
    let unknown: Vec<NonZeroU32> = answers
        .as_slice()
        .iter()
        .map(|answer| answer.question)
        .filter(|question| file.entry(*question).is_none())
        .collect();
    if !unknown.is_empty() {
        return Err(Refusal::UnknownQuestions { numbers: unknown });
    }
    let mut answered = file.clone();
    for answer in answers.as_slice() {
        // Every question was checked to be in the file above, so the file takes each verdict.
        answered
            .set_verdict(answer.question, Some(answer.verdict.clone()))
            .map_err(|missing| Refusal::UnknownQuestions {
                numbers: vec![missing.number],
            })?;
    }
    if let Err(incomplete) = answered.answers() {
        return Err(Refusal::Incomplete {
            problems: incomplete.problems,
        });
    }
    answered.mark_answered();
    Ok(answered)
}

impl Refusal {
    /// The refusal of the request, telling the human what to fix; `file` is the file the answers were for.
    pub(super) fn failure(&self, file: &QuestionsFile) -> Failure {
        let message = match self {
            Self::UnknownQuestions { numbers } => {
                let named: Vec<String> = numbers.iter().map(ToString::to_string).collect();
                format!("the questions file has no question {}", named.join(", "))
            }
            Self::Incomplete { problems } => format!("the answers are not complete:\n{}", describe(file, problems)),
        };
        Failure {
            kind: FailureKind::Invalid,
            message,
        }
    }
}

/// What a questions file the human saved says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Judgement {
    /// The file is not marked answered: the human is still at it.
    NotYet,
    /// The file is not marked answered, but its last line is the marker's word without its stars: the human most likely
    /// meant the marker and is told its form.
    MarkerWithoutStars,
    /// The file is marked answered and every question can be answered from its verdict.
    Answered,
    /// The file is marked answered, but some questions cannot be answered from their verdicts.
    Incomplete {
        /// The questions and what is wrong with each, in file order.
        problems: Vec<(NonZeroU32, AnswerProblem)>,
    },
}

/// What the file `file`, as the human saved it, says.
pub(super) fn judge(file: &QuestionsFile) -> Judgement {
    if file.has_unstarred_marker() {
        return Judgement::MarkerWithoutStars;
    }
    if !file.is_answered() {
        return Judgement::NotYet;
    }
    match file.answers() {
        Ok(_) => Judgement::Answered,
        Err(incomplete) => Judgement::Incomplete {
            problems: incomplete.problems,
        },
    }
}

/// The notification that the file at `path`, which the human marked answered for the task `task` of the agent `agent`, is
/// not complete; `problems` is [`describe`]'s list.
///
/// # Errors
/// [`TextError`] when the text cannot be rendered or is not a notification.
pub(super) fn incomplete_notification(
    texts: &QuestionsPrompts,
    context: &NoticeContext<'_>,
    path: &Path,
    problems: &str,
) -> Result<Notification, TextError> {
    let values = Variables::new()
        .with("agent", context.agent)?
        .with("task", context.task.as_str())?
        .with("file", path.display().to_string())?
        .with("problems", problems)?;
    let rendered = texts.render(QuestionsPrompt::NoticeIncomplete, &values)?;
    Ok(layout_notification(NoticeKind::Incomplete, context, &rendered)?)
}

/// The notification that the answers saved for the questions file at `path` are not taken yet, because the daemon cannot
/// read its history now; it keeps trying.
///
/// # Errors
/// [`TextError`] when the text cannot be rendered or is not a notification.
pub(super) fn not_taken_notification(
    texts: &QuestionsPrompts,
    context: &NoticeContext<'_>,
    path: &Path,
) -> Result<Notification, TextError> {
    let values = Variables::new()
        .with("agent", context.agent)?
        .with("task", context.task.as_str())?
        .with("file", path.display().to_string())?;
    let rendered = texts.render(QuestionsPrompt::NoticeNotTaken, &values)?;
    Ok(layout_notification(NoticeKind::Incomplete, context, &rendered)?)
}

/// The questions of `problems`, one on each line: its number, its title and what is wrong.
pub(super) fn describe(file: &QuestionsFile, problems: &[(NonZeroU32, AnswerProblem)]) -> String {
    let lines: Vec<String> = problems
        .iter()
        .map(|(number, problem)| {
            let title = file.entry(*number).map_or("", |entry| entry.title());
            format!("- question {number} ({title}): {problem}")
        })
        .collect();
    lines.join("\n")
}

/// Why a text of the questions cannot be made.
#[derive(Debug, thiserror::Error)]
pub(crate) enum TextError {
    /// A text cannot be rendered.
    #[error("cannot render a text of the questions")]
    Render(#[from] RenderQuestionsTextError),
    /// A variable name of the program is not valid.
    #[error("a variable of a text is not valid")]
    Variable(#[from] VariablesError),
    /// The rendered text is not a notification.
    #[error("the notification text is not valid")]
    Notification(#[from] InvalidNotification),
    /// The file is not answered properly, or the words for an accepted recommendation are not a verdict.
    #[error("the questions file cannot be handed to the task")]
    Expand(#[from] ExpandError),
}

/// `file` with the instructions of the template under its title, for the human who answers `task`.
///
/// # Errors
/// [`TextError`] when the template cannot be rendered.
pub(super) fn with_instructions(
    file: &QuestionsFile,
    texts: &QuestionsPrompts,
    task: &TaskId,
) -> Result<QuestionsFile, TextError> {
    if file.is_checks() || file.is_acceptance() {
        return Ok(file.clone());
    }
    let values = Variables::new().with("task_id", task.as_str())?;
    let mut prepared = file.clone();
    prepared.set_instructions(&texts.render(QuestionsPrompt::Instructions, &values)?);
    Ok(prepared)
}

/// What a task is told when its questions number `number` were answered: the answered `file`, without the instructions and
/// the marker, in the words of the template.
///
/// # Errors
/// [`TextError::Expand`] when the file is not answered properly; [`TextError`] when a text cannot be rendered.
pub(super) fn answers_prompt(
    file: &QuestionsFile,
    number: NonZeroU32,
    texts: &QuestionsPrompts,
) -> Result<String, TextError> {
    let expanded = expanded_answers(file, texts)?;
    Ok(texts.render(QuestionsPrompt::Answered, &answers_variables(number, &expanded)?)?)
}

/// What a task whose run still goes is told when the human answered its questions number `number`: the answers of the
/// answered `file`, in the words of the template for a run that goes on. The same answers are told the usual way when
/// the run ends; this text only reaches the run that is still at work.
///
/// # Errors
/// [`TextError::Expand`] when the file is not answered properly; [`TextError`] when a text cannot be rendered.
pub(super) fn answered_during_run_prompt(
    file: &QuestionsFile,
    number: NonZeroU32,
    texts: &QuestionsPrompts,
) -> Result<String, TextError> {
    let expanded = expanded_answers(file, texts)?;
    Ok(texts.render(
        QuestionsPrompt::AnsweredDuringRun,
        &answers_variables(number, &expanded)?,
    )?)
}

/// The answers of `file`, with each accepted recommendation replaced by its words from `texts`; both the text for an
/// answered task and the text for a task whose run still goes are made from it, so the two say the same answers.
///
/// # Errors
/// [`TextError::Expand`] when the file is not answered properly; [`TextError`] when a recommendation cannot be rendered.
fn expanded_answers(file: &QuestionsFile, texts: &QuestionsPrompts) -> Result<String, TextError> {
    // `expand` takes words that cannot fail; a rendering that does is kept and reported after it.
    let failed = RefCell::new(None);
    let expanded = file.expand(|recommendation| {
        let rendered = Variables::new()
            .with("recommendation", recommendation)
            .map_err(TextError::from)
            .and_then(|values| {
                texts
                    .render(QuestionsPrompt::Accepted, &values)
                    .map_err(TextError::from)
            });
        rendered.unwrap_or_else(|error| {
            failed.borrow_mut().get_or_insert(error);
            String::new()
        })
    })?;
    if let Some(error) = failed.into_inner() {
        return Err(error);
    }
    Ok(expanded)
}

/// The variables an answers text is rendered with: the `number` of the questions and the `answers`, `expanded` without
/// its trailing blank.
fn answers_variables(number: NonZeroU32, expanded: &str) -> Result<Variables, TextError> {
    Ok(Variables::new()
        .with("number", number.to_string())?
        .with("answers", expanded.trim_end())?)
}

pub(super) mod watch;

#[cfg(test)]
mod tests;
