//! After the last step of the ladder: a task handed over whose new holder went bad too, or a lead given a member's work
//! that went bad too, is not failed at once — the human is asked once, in a questions file of the harness's own text,
//! whether to start it once more in a new session of its agent or to stop it, and the answer does what it says.

use std::num::NonZeroU32;
use std::path::Path;

use agent_core::decide::ladder::Trouble;
use agent_core::decide::last_step::{
    AfterLastStep, Asked as AskedBefore, HeldBefore, LastStepAnswer, MembersWork, after_last_step, last_step_answer,
};
use agent_core::ids::TaskId;
use agent_core::kinds::Role;
use agent_core::log::LogEvent;
use agent_core::prompt::{HarnessPrompt, Variables, VariablesError};
use agent_core::questions::{Entry, QuestionsFile, Verdict};
use agent_core::state::{ItemPhase, Team, Timestamp};
use agent_core::status::TaskStatus;
use agent_runtime::harness_prompts::RenderTextError;
use agent_runtime::history::log_decision;
use agent_runtime::process::error_chain;
use agent_runtime::text_file::{ReplaceError, replace_text_file};

use super::briefing::reason_word;
use super::start::next_number;
use super::{Asked, Located, Notice, Owner, OwnerError};
use agent_core::protocol::EventKind;

/// The permission bits of a questions file the harness writes: the human's to read and edit.
const QUESTIONS_MODE: u32 = 0o600;

/// What the text of the question says of a task that no agent held before the one that holds it.
const NOBODY_BEFORE: &str = "none";

/// Why a question to the human cannot be written.
#[derive(Debug, thiserror::Error)]
pub(crate) enum LastStepQuestionError {
    /// A variable of the question is not valid.
    #[error("a variable of the question is not valid")]
    Variable(#[from] VariablesError),
    /// The question cannot be rendered.
    #[error("the question cannot be rendered")]
    Render(#[from] RenderTextError),
    /// The directory of the task's files cannot be made.
    #[error("cannot make the directory {path:?}")]
    Directory {
        /// The directory.
        path: std::path::PathBuf,
        /// What the system said.
        source: std::io::Error,
    },
    /// A stray questions file cannot be moved aside before writing the last-step question.
    #[error("the existing questions file cannot be set aside")]
    SetAside(#[from] super::question_files::SetAsideError),
    /// The file cannot be written.
    #[error("the questions file cannot be written")]
    Write(#[from] ReplaceError),
    /// The task is not in the state.
    #[error("the task {task} is not in the state")]
    LostTask {
        /// The task that was looked up.
        task: TaskId,
    },
}

impl Owner {
    /// The human is asked, in the task's next questions file, what becomes of `task`, whose runs went bad with `trouble`
    /// after the last step of the ladder; `None` when the task is not to be asked — mode `off`, asked once already, or
    /// neither taken over nor a lead given a member's work — or the question cannot be written (logged): the task then
    /// fails as before. A question written but not recorded in the state is removed, so no questions file is left that
    /// nothing answers.
    ///
    /// # Errors
    /// [`OwnerError`] when the task is gone or the state refuses the question.
    pub(super) async fn ask_after_last_step(
        &mut self,
        task: &TaskId,
        located: &Located,
        trouble: Trouble,
        now: Timestamp,
        events: &mut Vec<EventKind>,
    ) -> Result<Option<(TaskStatus, Option<Notice>)>, OwnerError> {
        if !self.asks_after_last_step(task, located.role)? {
            return Ok(None);
        }
        let (number, values) = {
            let found = self
                .parts
                .state
                .find_task(task)
                .ok_or_else(|| OwnerError::LostTask { task: task.clone() })?;
            let number = next_number(found.member).ok_or_else(|| OwnerError::QuestionNumbers { task: task.clone() })?;
            let held: Vec<&str> = found
                .member
                .past_holders()
                .iter()
                .map(|held| held.agent.name())
                .collect();
            let held = if held.is_empty() {
                NOBODY_BEFORE.to_owned()
            } else {
                held.join(", ")
            };
            (number, (found.member.agent().name().to_owned(), held))
        };
        let path = self.parts.store.home().questions_file(task, number);
        if let Err(error) = self.put_last_step_question(task, &values, trouble, number, now).await {
            // The human is told the task failed, as before the question existed: a task asked nothing is not held.
            tracing::warn!(
                event = LogEvent::QuestionsFileInvalid.as_str(),
                task = %task,
                path = %path.display(),
                error = %error_chain(&error),
                "the question after the last step cannot be written: the task fails"
            );
            return Ok(None);
        }
        let at = self.after_last_run(task)?;
        let recorded = self.parts.state.ask_after_last_step(task, trouble, number, at);
        if !matches!(recorded, Ok(true)) {
            // A question the state does not hold is never answered: its file goes, so that no orphan is left for the human.
            remove_question(task, &path).await;
            return match recorded {
                Ok(_) => Ok(None),
                Err(error) => Err(error.into()),
            };
        }
        log_decision("last_step", &format!("task={task}, trouble={trouble:?}"), "ask_human");
        let next = match self
            .ask(task, located, now, events, super::QuestionOrigin::Harness)
            .await?
        {
            Asked::Recorded(notice) => (TaskStatus::Questions, notice),
            Asked::Unusable { notice, .. } => (TaskStatus::Failed, Some(notice)),
        };
        Ok(Some(next))
    }

    /// Whether `task` of `role` is asked after its last step, as [`after_last_step`] decides from the state.
    fn asks_after_last_step(&self, task: &TaskId, role: Role) -> Result<bool, OwnerError> {
        let found = self
            .parts
            .state
            .find_task(task)
            .ok_or_else(|| OwnerError::LostTask { task: task.clone() })?;
        let asked = if found.member.asked_after_last_step().is_some() {
            AskedBefore::Once
        } else {
            AskedBefore::Never
        };
        let held = if found.member.past_holders().is_empty() {
            HeldBefore::Nobody
        } else {
            HeldBefore::Others
        };
        let work = if holds_work_of_a_stopped_member(found.team) {
            MembersWork::OfAStoppedMember
        } else {
            MembersWork::None
        };
        // The question belongs to the repository the task works for: its rules file holds its own mode.
        let mode = self.replacement_of_task(task)?.mode();
        Ok(after_last_step(mode, role, asked, held, work) == AfterLastStep::AskHuman)
    }

    /// Renders the question after the last step of `task` — the agent that holds it and those before it in `values` —
    /// and writes it to `task`'s questions file `number`.
    async fn put_last_step_question(
        &self,
        task: &TaskId,
        values: &(String, String),
        trouble: Trouble,
        number: NonZeroU32,
        now: Timestamp,
    ) -> Result<(), LastStepQuestionError> {
        let (agent, held) = values;
        let values = Variables::new()
            .with("task", task.as_str())?
            .with("agent", agent.as_str())?
            .with("held", held.as_str())?
            .with("reason", reason_word(trouble))?;
        let prompt = match self.parts.state.find_task(task) {
            Some(found) if found.role == Role::Member && !self.lead_can_use_work(found.team) => {
                HarnessPrompt::NoticeLastStepNoLead
            }
            Some(_) => HarnessPrompt::NoticeLastStep,
            None => return Err(LastStepQuestionError::LostTask { task: task.clone() }),
        };
        self.write_question_text(task, prompt, &values, number, now).await
    }

    /// Writes the question `prompt`, rendered with `values`, into the questions file `number` of `task`, and keeps it as
    /// asked. The text is the harness's own, not the agent's: the human answers it in the file.
    pub(super) async fn write_question_text(
        &self,
        task: &TaskId,
        prompt: HarnessPrompt,
        values: &Variables,
        number: NonZeroU32,
        now: Timestamp,
    ) -> Result<(), LastStepQuestionError> {
        let text = self.parts.texts.render(prompt, values)?;
        self.write_question_rendered(task, &text, number, now).await
    }

    /// Writes the already rendered question `text` into the questions file `number` of `task`, and keeps it as asked.
    pub(super) async fn write_question_rendered(
        &self,
        task: &TaskId,
        text: &str,
        number: NonZeroU32,
        now: Timestamp,
    ) -> Result<(), LastStepQuestionError> {
        let path = self.parts.store.home().questions_file(task, number);
        if let Some(directory) = path.parent() {
            tokio::fs::create_dir_all(directory)
                .await
                .map_err(|source| LastStepQuestionError::Directory {
                    path: directory.to_path_buf(),
                    source,
                })?;
        }
        super::question_files::set_aside_stray(self.parts.store.home(), task, number, text).await?;
        replace_text_file(&path, text, QUESTIONS_MODE).await?;
        super::question_files::keep_as_asked(self.parts.store.home(), task, number, text, now, QUESTIONS_MODE).await?;
        Ok(())
    }

    /// The status `task` goes to after the human answered its questions `number` in `file`: when those are its question
    /// after the last step, stopped for `b` or the recommendation — and a member's work is given to its lead only when
    /// the lead can use it (an integration team whose lead runs without a sandbox); otherwise the task stops and its item
    /// waits for the human — or queued for `a`; queued for any other questions.
    ///
    /// # Errors
    /// [`OwnerError`] when the task is gone.
    #[cfg(test)]
    pub(super) fn after_answer(
        &mut self,
        task: &TaskId,
        located: &Located,
        number: NonZeroU32,
        file: &QuestionsFile,
    ) -> Result<TaskStatus, OwnerError> {
        self.after_answer_with_cause(task, located, number, file)
            .map(|(status, _)| status)
    }

    /// What follows the human's answer to a question, together with the idle cause when it stops the task: a member's
    /// work is owed to its lead only when the lead can use it (`Owner::lead_can_use_work`); otherwise the cause is
    /// `Stopped(Human)` and nothing is owed.
    ///
    /// # Errors
    /// [`OwnerError`] when the task is gone.
    pub(super) fn after_answer_with_cause(
        &mut self,
        task: &TaskId,
        located: &Located,
        number: NonZeroU32,
        file: &QuestionsFile,
    ) -> Result<(TaskStatus, Option<agent_core::state::IdleCause>), OwnerError> {
        if let Some(id) = self.security_question_item(&located.team, task, number) {
            return self.answer_security_question(&located.team, id, file);
        }
        if let Some(answer) = self.answer_stage_question(task, number, file) {
            return Ok(answer);
        }
        let found = self
            .parts
            .state
            .find_task(task)
            .ok_or_else(|| OwnerError::LostTask { task: task.clone() })?;
        let matching_items: Vec<agent_core::ids::ItemId> = self
            .parts
            .state
            .team(&located.team)
            .map(|team| {
                team.items()
                    .iter()
                    .filter(|item| {
                        item.publish_question_task() == Some(task) && item.publish_question_number() == Some(number)
                    })
                    .map(agent_core::state::ItemProgress::id)
                    .collect()
            })
            .unwrap_or_default();
        if !matching_items.is_empty() {
            let answer = agent_core::decide::publish::publish_answer(file.entries().first().and_then(Entry::verdict));
            log_decision("publish_answer", &task.as_str(), &format!("{answer:?}"));
            let matching_branches: std::collections::HashSet<agent_core::ids::BranchName> =
                self.parts
                    .state
                    .team(&located.team)
                    .into_iter()
                    .flat_map(|team| {
                        matching_items.iter().filter_map(|id| {
                            team.item(*id).and_then(|item| {
                                item.publish_question_branch().cloned().or_else(|| match item.phase() {
                                    agent_core::state::ItemPhase::InProgress { branch, .. } => Some(branch.clone()),
                                    agent_core::state::ItemPhase::InReview { pr, .. }
                                    | agent_core::state::ItemPhase::Approved { pr, .. }
                                    | agent_core::state::ItemPhase::Fixing { pr, .. } => Some(pr.branch.clone()),
                                    agent_core::state::ItemPhase::Pending
                                    | agent_core::state::ItemPhase::Done { .. } => None,
                                })
                            })
                        })
                    })
                    .collect();
            let mut team_mut = self
                .parts
                .state
                .team_mut(&located.team)
                .ok_or_else(|| OwnerError::LostTeam {
                    team: located.team.clone(),
                })?;
            for id in &matching_items {
                if let Some(mut item) = team_mut.item_mut(*id) {
                    item.clear_publish_question();
                    if answer == agent_core::decide::publish::PublishAnswer::Retry {
                        item.reset_publish_tries();
                    }
                }
            }
            return match answer {
                agent_core::decide::publish::PublishAnswer::Retry => {
                    self.watch
                        .retry_at
                        .retain(|(t, b), _| !(t == &located.team && matching_branches.contains(b)));
                    Ok((TaskStatus::Queued, None))
                }
                agent_core::decide::publish::PublishAnswer::Stop => Ok((
                    TaskStatus::Stopped,
                    Some(agent_core::state::IdleCause::Stopped(
                        agent_core::state::StopCause::Human,
                    )),
                )),
            };
        }
        if found
            .member
            .round_overdue_question()
            .is_some_and(|question| question.number() == number)
        {
            return self.after_round_overdue_answer(task, file);
        }
        if found.member.asked_after_last_step() != Some(number) {
            return Ok((TaskStatus::Queued, None));
        }
        let reason = found.member.renewals().map(agent_core::state::Renewals::reason);
        let owed = reason.filter(|_| located.role == Role::Member && self.lead_can_use_work(found.team));
        let at = self.after_last_run(task)?;
        let answer = last_step_answer(file.entries().first().and_then(Entry::verdict));
        log_decision("last_step_answer", &task.as_str(), &format!("{answer:?}"));
        match answer {
            LastStepAnswer::OnceMore => Ok((TaskStatus::Queued, None)),
            LastStepAnswer::Stop => {
                let cause = self.last_step_stop_cause(task, owed, at)?;
                Ok((TaskStatus::Stopped, Some(cause)))
            }
        }
    }

    /// The idle cause of a task stopped by the last-step answer: when `owed` is the trouble of a member whose lead can
    /// use its work, the work is owed to its lead in the state, which is saved with the answer, so that a restart before
    /// the lead is told tells it all the same; otherwise the task is stopped by the human.
    ///
    /// # Errors
    /// [`OwnerError`] when the task is gone or the state cannot record the owed work; the stop answer then fails and
    /// the task is not stopped with a wrong cause.
    fn last_step_stop_cause(
        &mut self,
        task: &TaskId,
        owed: Option<Trouble>,
        at: Timestamp,
    ) -> Result<agent_core::state::IdleCause, OwnerError> {
        if let Some(trouble) = owed {
            self.parts.state.owe_lead(task, trouble, at)?;
            Ok(agent_core::state::IdleCause::WorkToLead)
        } else {
            Ok(agent_core::state::IdleCause::Stopped(
                agent_core::state::StopCause::Human,
            ))
        }
    }
}

impl Owner {
    /// What follows the human's answer to the question whether an overdue member gets one more session of its round: `a` or
    /// `ok` begins that session on the member's own worktree, any other answer leaves the task stopped for the round.
    ///
    /// # Errors
    /// [`OwnerError`] when the task is gone or its session cannot begin.
    fn after_round_overdue_answer(
        &mut self,
        task: &TaskId,
        file: &QuestionsFile,
    ) -> Result<(TaskStatus, Option<agent_core::state::IdleCause>), OwnerError> {
        match round_overdue_answer(file.entries().first().and_then(Entry::verdict)) {
            LastStepAnswer::OnceMore => {
                let at = self.after_last_run(task)?;
                let begun = self.parts.state.begin_holder_session(task, Trouble::RoundOverdue, at)?;
                // The overdue session moves to the one begun now, so that its briefing says the round is overdue.
                if !begun || !self.parts.state.renew_overdue_marker(task)? {
                    return Err(OwnerError::OverdueRoundUnrecorded { task: task.clone() });
                }
                self.log_overdue_session(task)?;
                Ok((TaskStatus::Queued, None))
            }
            LastStepAnswer::Stop => Ok((
                TaskStatus::Stopped,
                Some(agent_core::state::IdleCause::Stopped(
                    agent_core::state::StopCause::RoundOverdue,
                )),
            )),
        }
    }
}

impl Owner {
    /// Writes the decision row of the one new session of the overdue member `task`, with the round, item, minutes and limit
    /// of its cut, as the row of the cut has them.
    ///
    /// # Errors
    /// [`OwnerError`] when the task is gone or has no overdue session to name.
    fn log_overdue_session(&self, task: &TaskId) -> Result<(), OwnerError> {
        let found = self
            .parts
            .state
            .find_task(task)
            .ok_or_else(|| OwnerError::LostTask { task: task.clone() })?;
        let session = found
            .member
            .overdue_session()
            .ok_or_else(|| OwnerError::OverdueRoundUnrecorded { task: task.clone() })?;
        let item = found
            .team
            .round(session.round())
            .and_then(agent_core::state::Round::item)
            .map_or_else(|| "none".to_owned(), |item| item.to_string());
        log_decision(
            "round_overdue",
            &format!(
                "task={task}, round={}, item={item}, minutes={}, limit={}",
                session.round(),
                session.minutes(),
                session.limit()
            ),
            "new_session",
        );
        Ok(())
    }
}

/// What the human's answer to the question whether an overdue member gets one more session means: `ok` accepts the
/// recommended option `a`, so it gives the session too; any other answer is read as after the last step.
fn round_overdue_answer(verdict: Option<&Verdict>) -> LastStepAnswer {
    match verdict {
        Some(Verdict::Accept) => LastStepAnswer::OnceMore,
        other => last_step_answer(other),
    }
}

/// Removes the question after the last step of `task` at `path`, which the state does not hold; a failure is logged, as
/// the task fails either way.
async fn remove_question(task: &TaskId, path: &Path) {
    if let Err(error) = tokio::fs::remove_file(path).await {
        tracing::warn!(
            event = LogEvent::QuestionsFileInvalid.as_str(),
            task = %task,
            path = %path.display(),
            error = %error,
            "the question after the last step that the state does not hold cannot be removed"
        );
    }
}

/// Whether a member of `team` whose task stopped holds an item that is still worked on: its lead has its work.
fn holds_work_of_a_stopped_member(team: &Team) -> bool {
    team.crew()
        .roster()
        .into_iter()
        .filter(|(role, member)| *role == Role::Member && member.status() == TaskStatus::Stopped)
        .any(|(_, member)| {
            team.items().iter().any(|progress| match progress.phase() {
                ItemPhase::InProgress { assignee, .. } | ItemPhase::Fixing { assignee, .. } => {
                    assignee.as_str() == member.agent().name()
                }
                ItemPhase::Pending
                | ItemPhase::InReview { .. }
                | ItemPhase::Approved { .. }
                | ItemPhase::Done { .. } => false,
            })
        })
}

#[cfg(test)]
#[path = "last_step/tests.rs"]
mod tests;
