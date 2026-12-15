//! A checks answer that a run of the team wrote itself is not an answer of the human: it is not taken, the questions file
//! is put back as the harness asked it, and the human is told.
//!
//! Only a save of the file is judged here. `agent answer` and the dashboard are the human's own channels and are never
//! checked.

use std::path::Path;

use agent_core::decide::self_answer::{SelfAnswer, written_by_a_run};
use agent_core::ids::TaskId;
use agent_core::log::LogEvent;
use agent_core::prompt::{ChecksPrompt, Variables, VariablesError};
use agent_core::state::Timestamp;
use agent_runtime::checks_prompts::RenderChecksTextError;
use agent_runtime::history::{Flush, ReadError, Reader};
use agent_runtime::notify::InvalidNotification;
use agent_runtime::process::error_chain;
use agent_runtime::text_file::replace_text_file;

use super::WaitingQuestions;
use crate::daemon::notice::{NoticeContext, NoticeKind, layout_notification};
use crate::daemon::owner::Owner;

/// How long the owner waits for the history's writer to have the steps handed in before it reads them.
const HISTORY_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// What the log says instead of a step when the history cannot tell what the runs of the team did.
const HISTORY_UNREADABLE: &str = "history unreadable";

/// The mode of the note of a refusal.
const RESTORED_MODE: u32 = 0o644;

/// From when the steps of the runs count against an answer saved in a checks questions file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Window {
    /// From the moment the harness wrote the questions: the answers are found when the run that put the questions has just
    /// ended, so that what that run wrote — or read — is in the window, as a save during that run is.
    SinceTheAsk,
    /// From the moment the questions were put to the human: what the human saves after the run that put them is judged
    /// by what the runs did after it, not by the run that read the file to put the questions.
    SinceQuestioned,
}

/// Whether a save was judged, as far as the run that put the questions is concerned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Judged {
    /// The save was judged, or there was nothing to judge: the run that put the questions may be noted as judged.
    Settled,
    /// The save was refused because the history cannot be read: the answers are not taken, the run is not noted as
    /// judged, and the owner judges the save again on its ticks.
    Unreadable,
    /// The questions file itself cannot be read, so the save was not looked at. The run is not noted as judged, and the
    /// save is not judged again: a later save of the file is looked at afresh.
    NotLookedAt,
}

/// What was judged of a save of a checks questions file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum SaveJudged {
    /// No run of the team wrote the file after the questions were asked: the answers are the human's.
    Human,
    /// A run of the team wrote the answers: they are not taken.
    Refused,
    /// The history cannot tell: the answers are not taken, and the run that put the questions stays unjudged, so that
    /// the next look is from the ask again.
    Unreadable,
}

/// Whether the questions file was put back after a refusal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Restored {
    /// The file holds the questions as the harness asked them again.
    FromTheCopy,
    /// No copy of the questions as asked exists (they were asked by an earlier version), so the file is as it was written.
    NoCopy,
}

/// What the history says of the runs of the team since the questions were asked.
#[derive(Debug)]
enum Looked {
    /// A step of a run wrote the file.
    Written(SelfAnswer),
    /// No step wrote the file.
    Clean,
    /// The history cannot be read.
    Unreadable(String),
}

/// Why the notification of a refused self-answer cannot be made.
#[derive(Debug, thiserror::Error)]
enum SelfAnsweredNoticeError {
    /// A variable name of the program is not valid.
    #[error("a variable of the notification text is not valid")]
    Variable(#[from] VariablesError),
    /// The text cannot be rendered.
    #[error("cannot render the notification text")]
    Render(#[from] RenderChecksTextError),
    /// The rendered text is not a notification.
    #[error("the notification text is not valid")]
    Invalid(#[from] InvalidNotification),
}

impl Owner {
    /// Judges the answers saved in the checks questions file `file` of `open`: when a run of the team wrote the file
    /// since the questions were asked, the answers are refused, the file put back and the human told.
    ///
    /// A history that cannot be read refuses the save without a notice: the next save, or `agent answer`, is judged
    /// again.
    pub(super) async fn judge_saved_checks(
        &mut self,
        task: &TaskId,
        open: &WaitingQuestions,
        mode: u32,
        window: Window,
    ) -> SaveJudged {
        let since = self.window_start(task, open, window).await;
        let looked = self.look_for_a_write(open, since).await;
        let written = match looked {
            Looked::Clean => return SaveJudged::Human,
            Looked::Written(written) => written,
            Looked::Unreadable(error) => {
                let span = tracing::error_span!("task", team = %open.located.team, task = %task);
                let _entered = span.enter();
                tracing::warn!(
                    event = LogEvent::QuestionsSelfAnswered.as_str(),
                    task = %task,
                    evidence = HISTORY_UNREADABLE,
                    error = %error,
                    "the answers saved in the checks questions file are not taken: the history cannot be read"
                );
                return SaveJudged::Unreadable;
            }
        };
        let restored = self.restore_asked_text(task, open, mode).await;
        {
            let span = tracing::error_span!("task", team = %open.located.team, task = %task);
            let _entered = span.enter();
            tracing::warn!(
                event = LogEvent::QuestionsSelfAnswered.as_str(),
                task = %task,
                run = %written.run,
                at = %written.at,
                evidence = %written.evidence,
                "a run of the team wrote the answers of the checks itself: they are not taken"
            );
        }
        self.tell_self_answered(task, open, &written, restored);
        SaveJudged::Refused
    }

    /// The window a save of a checks file is judged in: from the ask while the run that put the questions has not been
    /// judged (a crash may have come between its end and its judgement), from the moment the human was asked after.
    /// Questions asked by an earlier version have neither note, and the two windows are the same for them.
    pub(super) async fn window_of_a_save(&self, saved: &super::Saved) -> Window {
        let marker = self
            .parts
            .store
            .home()
            .questions_run_judged_file(&saved.task, saved.number);
        match tokio::fs::try_exists(&marker).await {
            Ok(true) => Window::SinceQuestioned,
            Ok(false) => Window::SinceTheAsk,
            Err(error) => {
                // The longer window is the safe side: it can only refuse more.
                tracing::warn!(task = %saved.task, error = %error, "the note of the judged run cannot be looked at");
                Window::SinceTheAsk
            }
        }
    }

    /// Notes that the run that put the questions has been judged, when the questions were asked with a note of their
    /// time (an earlier version's were not, and are judged from their own time in both windows).
    pub(super) async fn note_run_judged(&self, task: &TaskId, open: &WaitingQuestions) {
        let home = self.parts.store.home();
        match tokio::fs::try_exists(&home.questions_checked_since_file(task, open.number)).await {
            Ok(true) => {}
            Ok(false) => return,
            Err(error) => {
                tracing::warn!(task = %task, error = %error, "the note of the time the checks were asked cannot be looked at");
                return;
            }
        }
        let marker = home.questions_run_judged_file(task, open.number);
        if let Err(error) = replace_text_file(&marker, "judged\n", RESTORED_MODE).await {
            // Without the marker the next save is judged from the ask: it can only refuse more.
            tracing::warn!(task = %task, error = %error_chain(&error), "the note of the judged run cannot be kept");
        }
    }

    /// The time from which the steps of the runs count in `window`. The harness notes the time it wrote the questions
    /// and the time it last refused answers; a home without the note (the questions were asked by an earlier version) has
    /// only the time the questions were asked.
    async fn window_start(&self, task: &TaskId, open: &WaitingQuestions, window: Window) -> Timestamp {
        let note = self.parts.store.home().questions_checked_since_file(task, open.number);
        let noted = match tokio::fs::read_to_string(&note).await {
            Ok(text) => match text.trim().parse::<Timestamp>() {
                Ok(noted) => Some(noted),
                Err(error) => {
                    // A note that is not a time is a damaged one: the questions' own time is the safe, later, side.
                    tracing::warn!(task = %task, error = %error, "the note of the time the checks were asked holds no time");
                    None
                }
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => {
                tracing::warn!(task = %task, error = %error, "the note of the time the checks were asked cannot be read");
                None
            }
        };
        match (window, noted) {
            (Window::SinceTheAsk, Some(noted)) => noted,
            (Window::SinceQuestioned, Some(noted)) => noted.max(open.asked_at),
            (Window::SinceTheAsk | Window::SinceQuestioned, None) => open.asked_at,
        }
    }

    /// What the recorded steps of the runs of the team say about writes of the questions file since `since`.
    async fn look_for_a_write(&self, open: &WaitingQuestions, since: Timestamp) -> Looked {
        match self.history.flush_within_async(HISTORY_WAIT).await {
            Flush::Done => {}
            Flush::TimedOut => {
                return Looked::Unreadable("the history's writer did not answer in time".to_owned());
            }
        }
        let history = self.parts.store.home().history_file();
        let team = open.located.team.clone();
        let file = open.path.clone();
        let read = move || -> Result<Option<SelfAnswer>, ReadError> {
            let reader = Reader::open(&history)?;
            let mut steps = Vec::new();
            for row in reader.runs_of_team(&team)? {
                // A run that ended before the questions were asked has no step that counts.
                if row.end.as_ref().is_some_and(|end| end.value.at < since) {
                    continue;
                }
                steps.extend(
                    reader
                        .steps(&row.start.value.run)?
                        .into_iter()
                        .map(|stored| stored.value),
                );
            }
            Ok(written_by_a_run(&steps, &file, since))
        };
        match tokio::task::spawn_blocking(read).await {
            Ok(Ok(Some(written))) => Looked::Written(written),
            Ok(Ok(None)) => Looked::Clean,
            Ok(Err(error)) => Looked::Unreadable(error_chain(&error)),
            Err(error) => Looked::Unreadable(error.to_string()),
        }
    }

    /// Puts the questions file back as the harness asked it and notes the time of the refusal; without a copy of the
    /// asked text the file is left as it is.
    async fn restore_asked_text(&self, task: &TaskId, open: &WaitingQuestions, mode: u32) -> Restored {
        let home = self.parts.store.home();
        match Timestamp::now(&self.parts.clock) {
            Ok(now) => {
                let note = home.questions_checked_since_file(task, open.number);
                if let Err(error) = replace_text_file(&note, &now.to_string(), RESTORED_MODE).await {
                    // Without the note the next save of the human is judged by the steps since the ask: the safe side.
                    tracing::warn!(task = %task, error = %error_chain(&error), "the time of a refused self-answer cannot be kept");
                }
            }
            Err(error) => {
                tracing::warn!(task = %task, %error, "the clock gives no time to note a refused self-answer by");
            }
        }
        let copy = home.questions_asked_file(task, open.number);
        let text = match tokio::fs::read_to_string(&copy).await {
            Ok(text) => text,
            Err(error) => {
                if error.kind() != std::io::ErrorKind::NotFound {
                    tracing::warn!(task = %task, error = %error, "the copy of the questions as asked cannot be read");
                }
                return Restored::NoCopy;
            }
        };
        match replace_text_file(&open.path, &text, mode).await {
            Ok(()) => Restored::FromTheCopy,
            Err(error) => {
                tracing::warn!(task = %task, error = %error_chain(&error), "the questions file cannot be put back");
                Restored::NoCopy
            }
        }
    }

    /// Queues the notification that the answers of `open` were written by a run of the team and not taken.
    fn tell_self_answered(&self, task: &TaskId, open: &WaitingQuestions, written: &SelfAnswer, restored: Restored) {
        let Some(pulls) = self.pulls.as_ref() else {
            tracing::error!(
                event = LogEvent::NotificationFailed.as_str(),
                task = %task,
                "a refused self-answer cannot be told: the checks have no texts"
            );
            return;
        };
        let now = match Timestamp::now(&self.parts.clock) {
            Ok(now) => now,
            Err(error) => {
                tracing::error!(event = LogEvent::NotificationFailed.as_str(), task = %task, %error, "the clock gives no time for a notification");
                return;
            }
        };
        let context = match self.notice_context(task, now, None) {
            Ok(context) => context,
            Err(error) => {
                tracing::error!(event = LogEvent::NotificationFailed.as_str(), task = %task, %error, "a notification of a refused self-answer has no task context");
                return;
            }
        };
        let prompt = match restored {
            Restored::FromTheCopy => ChecksPrompt::NoticeSelfAnswered,
            Restored::NoCopy => ChecksPrompt::NoticeSelfAnsweredKept,
        };
        match self_answered_notification(pulls.checks(), prompt, task, open, written, &context) {
            Ok(notification) => self.notify(now, &open.located, task, notification),
            Err(error) => {
                tracing::error!(
                    event = LogEvent::NotificationFailed.as_str(),
                    task = %task,
                    error = %error_chain(&error),
                    "the notification of a refused self-answer cannot be made"
                );
            }
        }
    }
}

/// The notification that the answers of `open` were written by a run of the team: `prompt` is its text.
fn self_answered_notification(
    texts: &agent_runtime::checks_prompts::ChecksPrompts,
    prompt: ChecksPrompt,
    task: &TaskId,
    open: &WaitingQuestions,
    written: &SelfAnswer,
    context: &NoticeContext<'_>,
) -> Result<agent_runtime::notify::Notification, SelfAnsweredNoticeError> {
    let file: &Path = &open.path;
    let values = Variables::new()
        .with("task", task.as_str())?
        .with("number", open.number.to_string())?
        .with("file", file.display().to_string())?
        .with("run", written.run.to_string())?
        .with("evidence", &written.evidence)?;
    let rendered = texts.render(prompt, &values)?;
    Ok(layout_notification(NoticeKind::Incomplete, context, &rendered)?)
}
