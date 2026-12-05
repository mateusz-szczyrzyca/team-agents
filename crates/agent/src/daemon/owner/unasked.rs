//! Unasked questions left behind when a run ends `DONE` or `SLEEPING`.
//!
//! When an agent writes its questions file — or a lead woken to relay the checks question finishes its relay run — and
//! ends with `DONE` or `SLEEPING` instead of `QUESTIONS`, the owner rewrites the run end to `QUESTIONS` so the human
//! is asked and any answers saved during the run are adopted.

use std::num::NonZeroU32;

use agent_core::ids::TaskId;
use agent_core::log::LogEvent;
use agent_core::questions::{MAX_QUESTIONS_BYTES, QuestionsFile};
use agent_core::state::RunEnd;
use agent_core::status::RunOutcome;
use agent_runtime::text_file::read_text_file;

use super::start::next_number;
use super::{Located, Owner, error_chain};

/// Why a run that ended `DONE` or `SLEEPING` has an unasked question to put to the human.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Unasked {
    /// The lead was woken to relay the checks question, and that question is still not in the state.
    Checks,
    /// The run wrote or changed an open questions file at the task's next question number.
    File,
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
        let path = self.parts.store.home().questions_file(task, next);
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
                outcome: RunOutcome::Done | RunOutcome::Sleeping | RunOutcome::Failed
            } | RunEnd::NoStatus { .. }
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

        let path = self.parts.store.home().questions_file(task, next);
        let current = match read_text_file(&path, MAX_QUESTIONS_BYTES).await {
            Ok(Some(file)) => file.text,
            Ok(None) => return None,
            Err(error) => {
                tracing::debug!(
                    team = %located.team,
                    task = %task,
                    path = %path.display(),
                    error = %error_chain(&error),
                    "questions file unreadable while checking for unasked questions"
                );
                return None;
            }
        };
        if !changed_since_start(at_start, next, &current) {
            return None;
        }
        let parsed = match QuestionsFile::parse(&current) {
            Ok(file) => file,
            Err(error) => {
                tracing::debug!(
                    team = %located.team,
                    task = %task,
                    path = %path.display(),
                    error = %error_chain(&error),
                    "questions file invalid while checking for unasked questions"
                );
                return None;
            }
        };
        if parsed.is_answered() {
            return None;
        }
        Some((next, Unasked::File))
    }
}

/// Whether the questions file at `next` was written or changed since the run was planned.
fn changed_since_start(at_start: Option<(NonZeroU32, AtStart)>, next: NonZeroU32, _current: &str) -> bool {
    let Some((number, snapshot)) = at_start else {
        return false;
    };
    if number != next {
        return true;
    }
    match snapshot {
        AtStart::Absent => true,
        AtStart::Text(_) => false,
        AtStart::Unreadable => true,
    }
}

#[cfg(test)]
mod tests;
