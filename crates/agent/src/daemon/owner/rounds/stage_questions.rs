//! The question the human answers at the fix-pass limit of a failed `after_pr_published` check: asked once for each
//! approved tip, kept in `records/<task>/stage-questions.json`, and answered for all items of the pull request at once.

use agent_core::config::StageName;
use agent_core::ids::{ItemId, TaskId, TeamId};
use agent_core::prompt::{AutopilotPrompt, Variables};
use agent_core::review_findings::Report;
use agent_core::state::{CommitId, PullRequest, StageCheckRecord, StageQuestion, StageQuestionState, Timestamp};
use agent_core::status::TaskStatus;

use super::{Lead, Owner, OwnerError, Pulls};
use crate::daemon::owner::start::next_number;
use crate::daemon::owner::{Asked, QuestionOrigin};

/// A failed stage check that holds approved items at their fix-pass limit: what the question tells and keeps.
pub(super) struct Held<'a> {
    /// The team of the items.
    pub(super) team: &'a TeamId,
    /// The lead task, whose question it is.
    pub(super) lead: &'a Lead,
    /// The approved pull request of the items.
    pub(super) pr: &'a PullRequest,
    /// The approved items the answer applies to.
    pub(super) items: &'a [ItemId],
    /// The approved tip the failed checks judged.
    pub(super) tip: &'a CommitId,
    /// The failed checks, named in the question.
    pub(super) failed: &'a [StageCheckRecord],
    /// The findings a refusal sends the items back with.
    pub(super) report: &'a Report,
}

impl Owner {
    /// The stage question of the lead task `task` for the approved tip `tip`, if one was asked.
    pub(super) fn stage_question_at(&self, task: &TaskId, tip: &CommitId) -> Option<&StageQuestion> {
        self.watch
            .stage_questions
            .get(task)?
            .iter()
            .find(|question| &question.tip == tip)
    }

    /// Writes the question of `held` to its lead task and waits for the answer. Asked once for each task and tip: a
    /// question already kept at the tip is left as it is.
    ///
    /// # Errors
    /// [`OwnerError`] when the question cannot be written, kept or asked, or the task is gone.
    pub(super) async fn ask_stage_question(
        &mut self,
        pulls: &Pulls,
        held: &Held<'_>,
        now: Timestamp,
    ) -> Result<(), OwnerError> {
        let task = &held.lead.task;
        if self.stage_question_at(task, held.tip).is_some() {
            return Ok(());
        }
        let number =
            next_number(&self.member_mut(task)?.1).ok_or_else(|| OwnerError::QuestionNumbers { task: task.clone() })?;
        let checks = held
            .failed
            .iter()
            .map(|record| record.check.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let findings = held
            .report
            .findings
            .iter()
            .map(|finding| finding.text.as_str())
            .collect::<Vec<_>>()
            .join("\n\n");
        let values = Variables::new()
            .with("task", task.as_str())?
            .with("stage", StageName::AfterPrPublished.as_str())?
            .with("pr", held.pr.number.to_string())?
            .with("commit", held.tip.as_str())?
            .with("checks", checks)?
            .with("findings", findings)?;
        let text = pulls.texts().render(AutopilotPrompt::StageQuestion, &values)?;
        self.write_question_rendered(task, &text, number, now).await?;
        let question = StageQuestion {
            number,
            tip: held.tip.clone(),
            pr: held.pr.number,
            items: held.items.to_vec(),
            report: held.report.clone(),
            state: StageQuestionState::Waiting,
            applied: false,
        };
        self.keep_stage_question(task, question).await?;
        let located = self.locate(task)?;
        let mut events = Vec::new();
        let (status, notice) = match self
            .ask(task, &located, now, &mut events, QuestionOrigin::Harness)
            .await?
        {
            Asked::Recorded(notice) => (TaskStatus::Questions, notice),
            Asked::Unusable { notice, .. } => (TaskStatus::Failed, Some(notice)),
        };
        // The lead takes the question's status the way a checker does: from Queued through Running.
        match self.member_mut(task)?.1.status() {
            TaskStatus::Running | TaskStatus::Waiting => self.move_to(task, held.team, status, &mut events)?,
            TaskStatus::Queued => {
                self.move_to(task, held.team, TaskStatus::Running, &mut events)?;
                self.move_to(task, held.team, status, &mut events)?;
            }
            TaskStatus::Stopped
            | TaskStatus::Questions
            | TaskStatus::Paused
            | TaskStatus::Failed
            | TaskStatus::Done => {}
        }
        self.commit(task, &located, now, events, notice).await
    }

    /// Keeps `question` among the stage questions of `task` and writes them to its file; the list in memory changes
    /// only once the file is written.
    ///
    /// # Errors
    /// [`OwnerError`] when the file cannot be written.
    async fn keep_stage_question(&mut self, task: &TaskId, question: StageQuestion) -> Result<(), OwnerError> {
        let mut questions = self.watch.stage_questions.get(task).cloned().unwrap_or_default();
        questions.push(question);
        self.parts.store.save_stage_questions(task, &questions).await?;
        self.watch.stage_questions.insert(task.clone(), questions);
        Ok(())
    }
}
