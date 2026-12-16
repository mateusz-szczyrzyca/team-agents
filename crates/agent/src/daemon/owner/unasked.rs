//! Unasked questions left behind when a run ends `DONE` or `SLEEPING`.
//!
//! When an agent writes its questions file — or a lead woken to relay the checks question finishes its relay run — and
//! ends with `DONE` or `SLEEPING` instead of `QUESTIONS`, the owner rewrites the run end to `QUESTIONS` so the human
//! is asked and any answers saved during the run are adopted.

use std::io;
use std::num::NonZeroU32;
use std::path::Path;

use agent_core::ids::TaskId;
use agent_core::log::LogEvent;
use agent_core::questions::MAX_QUESTIONS_BYTES;
use agent_core::state::RunEnd;
use agent_core::status::RunOutcome;
use agent_runtime::text_file::read_text_file;

use crate::daemon::questions::{self, QuestionsProblem};

use super::start::next_number;
use super::{Located, Owner, error_chain};

/// Why a run that ended `DONE` or `SLEEPING` has an unasked question to put to the human.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Unasked {
    /// The lead was woken to relay the checks question, and that question is still not in the state.
    Checks,
    /// The run wrote or changed an open questions file at the task's next question number.
    File,
    /// The run wrote or changed a file at the task's next question number that is not a questions file in the form:
    /// the questions end sends the agent back to rewrite it.
    Unparsed,
}

/// What a task's next questions file held when its run was planned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum AtStart {
    /// No file existed at the next question number when the run was planned.
    Absent,
    /// A file existed and held this UTF-8 text when the run was planned.
    Text(String),
    /// A file existed but could not be read as UTF-8 within the size limit when the run was planned.
    Unreadable,
}

impl Owner {
    /// Snapshots `task`'s next questions file before its run is planned, so a stale file already on disk is not
    /// mistaken for one the run wrote.
    pub(super) async fn remember_questions_at_start(&mut self, task: &TaskId) {
        let Some(next) = self
            .parts
            .state
            .find_task(task)
            .and_then(|found| next_number(found.member))
        else {
            self.questions_at_start.remove(task);
            return;
        };
        let path = self.parts.store.home().run_questions_file(task, next);
        let at_start = match read_text_file(&path, MAX_QUESTIONS_BYTES).await {
            Ok(None) => AtStart::Absent,
            Ok(Some(file)) => AtStart::Text(file.text),
            Err(error) => {
                tracing::debug!(
                    task = %task,
                    path = %path.display(),
                    error = %error_chain(&error),
                    "questions file unreadable when planning run"
                );
                AtStart::Unreadable
            }
        };
        self.questions_at_start.insert(task.clone(), (next, at_start));
    }

    /// Checks whether a run of `task` that ended with `end` left an unasked checks question or an open questions file
    /// written or changed during the run.
    pub(super) async fn unasked_question(
        &mut self,
        task: &TaskId,
        located: &Located,
        end: &RunEnd,
    ) -> Option<(NonZeroU32, Unasked)> {
        let at_start = self.questions_at_start.remove(task);
        if !matches!(
            end,
            RunEnd::Reported {
                outcome: RunOutcome::Done | RunOutcome::Sleeping
            }
        ) {
            return None;
        }
        let found = self.parts.state.find_task(task)?;
        let next = next_number(found.member)?;
        let started_at = found
            .member
            .current_run()
            .or_else(|| found.member.runs().last())
            .map(agent_core::state::Run::started_at);
        let already_asked = found
            .member
            .questions()
            .iter()
            .any(|question| question.number() == next);

        match self.parts.store.load_checks_record(task).await {
            Ok(Some(record)) => {
                if let Some(asked) = record.asked
                    && asked.number == next
                    && !already_asked
                    && started_at.is_some_and(|started| started >= asked.at)
                {
                    return Some((next, Unasked::Checks));
                }
            }
            Ok(None) => {}
            Err(error) => {
                // Logged side effect: an unreadable checks record must not hold or fail the run end.
                tracing::warn!(
                    event = LogEvent::QuestionsFileInvalid.as_str(),
                    team = %located.team,
                    task = %task,
                    error = %error_chain(&error),
                    "the checks record cannot be read while checking for unasked questions"
                );
                return None;
            }
        }

        let path = self.parts.store.home().run_questions_file(task, next);
        let loaded = match questions::read(&path).await {
            Ok(loaded) => loaded,
            Err(QuestionsProblem::Read { source, .. }) if source.kind() == io::ErrorKind::NotFound => {
                return None;
            }
            Err(error) => {
                if !unparsed_changed(at_start, next, &path).await {
                    tracing::debug!(
                        team = %located.team,
                        task = %task,
                        path = %path.display(),
                        error = %error_chain(&error),
                        "questions file unreadable or invalid while checking for unasked questions"
                    );
                    return None;
                }
                // The agent believes it asked: put the file through the questions end, which sends it back to rewrite
                // the file in the form instead of leaving it waiting for an answer nobody was asked for (#923).
                tracing::warn!(
                    event = LogEvent::QuestionsFileInvalid.as_str(),
                    team = %located.team,
                    task = %task,
                    path = %path.display(),
                    error = %error_chain(&error),
                    "a run that ended DONE or SLEEPING wrote a questions file that is not in the form: it is handled as questions"
                );
                return Some((next, Unasked::Unparsed));
            }
        };
        if loaded.file.is_answered() || !changed_since_start(at_start, next, &loaded.text) {
            return None;
        }
        Some((next, Unasked::File))
    }
}

/// Whether a file at `next` that is not a questions file in the form was written or changed since the run was planned:
/// by its raw text when it reads as text within the limit, otherwise only when no file was there at the start.
async fn unparsed_changed(at_start: Option<(NonZeroU32, AtStart)>, next: NonZeroU32, path: &Path) -> bool {
    match read_text_file(path, MAX_QUESTIONS_BYTES).await {
        Ok(Some(file)) => changed_since_start(at_start, next, &file.text),
        // The file went away after the read that failed: there is nothing left to ask.
        Ok(None) => false,
        Err(_) => at_start.is_none_or(|(number, snapshot)| number == next && snapshot == AtStart::Absent),
    }
}

/// Whether the questions file at `next` was written or changed since the run was planned.
fn changed_since_start(at_start: Option<(NonZeroU32, AtStart)>, next: NonZeroU32, current: &str) -> bool {
    let Some((number, snapshot)) = at_start else {
        return true;
    };
    if number != next {
        return false;
    }
    match snapshot {
        AtStart::Absent => true,
        AtStart::Text(before) => before != current,
        AtStart::Unreadable => false,
    }
}

#[cfg(test)]
mod tests;
