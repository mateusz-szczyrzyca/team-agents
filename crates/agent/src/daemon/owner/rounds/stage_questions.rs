//! The question the human answers at the fix-pass limit of a failed `after_pr_published` check: asked once for each
//! approved tip, kept in `records/<task>/stage-questions.json`, and answered for all items of the pull request at once.

use std::num::NonZeroU32;

use agent_core::config::StageName;
use agent_core::decide::round::RoundPolicy;
use agent_core::decide::security::answer_allows;
use agent_core::ids::{ItemId, TaskId, TeamId};
use agent_core::prompt::{AutopilotPrompt, Variables};
use agent_core::protocol::EventKind;
use agent_core::questions::{Entry, QuestionsFile};
use agent_core::review_findings::Report;
use agent_core::state::{
    CommitId, ItemPhase, PullRequest, StageCheckRecord, StageQuestion, StageQuestionState, Timestamp,
};
use agent_core::status::ItemStatus;
use agent_core::status::TaskStatus;

use super::{Lead, Owner, OwnerError, Pulls};
use crate::daemon::owner::Located;
use crate::daemon::owner::start::next_number;
use crate::daemon::owner::teams::Look;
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

    /// Keeps `question` among the stage questions of `task` and writes them to its file.
    ///
    /// # Errors
    /// [`OwnerError`] when the file cannot be written.
    async fn keep_stage_question(&mut self, task: &TaskId, question: StageQuestion) -> Result<(), OwnerError> {
        let mut questions = self.watch.stage_questions.get(task).cloned().unwrap_or_default();
        questions.push(question);
        self.save_stage_questions_of(task, questions).await
    }

    /// Writes `questions` as the stage questions of `task`; the list in memory changes only once the file is written.
    ///
    /// # Errors
    /// [`OwnerError`] when the file cannot be written.
    async fn save_stage_questions_of(
        &mut self,
        task: &TaskId,
        questions: Vec<StageQuestion>,
    ) -> Result<(), OwnerError> {
        self.parts.store.save_stage_questions(task, &questions).await?;
        self.watch.stage_questions.insert(task.clone(), questions);
        Ok(())
    }

    /// The stage question numbered `number` in the lead task `task`, if one was asked there.
    pub(in crate::daemon::owner) fn stage_question_numbered(
        &self,
        task: &TaskId,
        number: NonZeroU32,
    ) -> Option<&StageQuestion> {
        self.watch
            .stage_questions
            .get(task)?
            .iter()
            .find(|question| question.number == number)
    }

    /// Records the human's answer `file` to the stage question `number` of `task`, then applies it. The answer covers
    /// all the items of the question: an allowed change goes on under the usual merge guards, and a refused one sends
    /// the items back to fix, with their fix-pass allowance renewed once. An answer that was given before is left as it is.
    ///
    /// # Errors
    /// [`OwnerError`] when the questions file, the state or a fix pass cannot be written.
    pub(in crate::daemon::owner) async fn settle_stage_answer(
        &mut self,
        located: &Located,
        task: &TaskId,
        number: NonZeroU32,
        file: &QuestionsFile,
    ) -> Result<(), OwnerError> {
        let Some(question) = self.stage_question_numbered(task, number).cloned() else {
            return Ok(());
        };
        if question.state != StageQuestionState::Waiting {
            return Ok(());
        }
        // The same words as the security question allow: `a` or `allow`; any other answer refuses.
        let state = if answer_allows(file.entries().first().and_then(Entry::verdict)) {
            StageQuestionState::Allowed
        } else {
            StageQuestionState::Refused
        };
        let answered = StageQuestion { state, ..question };
        self.replace_stage_question(task, answered.clone()).await?;
        self.apply_stage_answer(located, task, answered).await
    }

    /// Replaces the stage question with the number of `question` in `task`, and writes the list.
    async fn replace_stage_question(&mut self, task: &TaskId, question: StageQuestion) -> Result<(), OwnerError> {
        let mut questions = self.watch.stage_questions.get(task).cloned().unwrap_or_default();
        for kept in &mut questions {
            if kept.number == question.number {
                *kept = question.clone();
            }
        }
        self.save_stage_questions_of(task, questions).await
    }

    /// Applies the answer of `question` once: a refusal renews the fix-pass allowance of its items and sends them back
    /// with the findings it was asked about. An allowed answer needs nothing more: the merge reads it.
    async fn apply_stage_answer(
        &mut self,
        located: &Located,
        task: &TaskId,
        question: StageQuestion,
    ) -> Result<(), OwnerError> {
        if question.applied {
            return Ok(());
        }
        if question.state == StageQuestionState::Refused {
            self.send_back_refused_stage(located, &question).await?;
        }
        let applied = StageQuestion {
            applied: true,
            ..question
        };
        self.replace_stage_question(task, applied).await
    }

    /// Renews the fix-pass allowance of the items of a refused stage question once, and sends them back with its
    /// findings. The items that cannot go back are left waiting, as the merge waits for them.
    async fn send_back_refused_stage(&mut self, located: &Located, question: &StageQuestion) -> Result<(), OwnerError> {
        let team = &located.team;
        let policy = {
            let found = self
                .parts
                .state
                .team(team)
                .ok_or_else(|| OwnerError::LostTeam { team: team.clone() })?;
            RoundPolicy::new(found.merge(), self.parts.settings.config_for(found.repo()).review())
        };
        {
            let mut team_mut = self
                .parts
                .state
                .team_mut(team)
                .ok_or_else(|| OwnerError::LostTeam { team: team.clone() })?;
            for id in &question.items {
                let mut item = team_mut.item_mut(*id).ok_or_else(|| OwnerError::LostItem {
                    team: team.clone(),
                    item: *id,
                })?;
                if item.findings().is_none() {
                    item.start_findings();
                }
                if let Some(context) = item.findings_mut().and_then(|ledger| ledger.verification_mut()) {
                    context.extra_fix_passes = context.extra_fix_passes.saturating_add(policy.fix_passes);
                }
            }
        }
        let pr = self.approved_pull_request(team, &question.items)?;
        let lead = self.lead_of(team)?;
        let (started, _) = self.send_back_stage_items(team, &lead, &pr, &question.items, &question.report)?;
        if started.is_empty() {
            return Ok(());
        }
        let mut look = Look::default();
        look.changed = true;
        for id in started {
            let round = self.round_of_item(team, id)?;
            look.events.push(EventKind::ItemStatus {
                team: team.clone(),
                item: id,
                round,
                status: ItemStatus::InProgress,
            });
        }
        self.look_at(team);
        self.finish_look(team, look).await
    }

    /// The approved pull request the items of a question are in: the first of them still approved.
    fn approved_pull_request(&self, team: &TeamId, items: &[ItemId]) -> Result<PullRequest, OwnerError> {
        let found = self
            .parts
            .state
            .team(team)
            .ok_or_else(|| OwnerError::LostTeam { team: team.clone() })?;
        items
            .iter()
            .find_map(|id| match found.item(*id)?.phase() {
                ItemPhase::Approved { pr, .. } => Some(pr.clone()),
                ItemPhase::Pending
                | ItemPhase::InProgress { .. }
                | ItemPhase::InReview { .. }
                | ItemPhase::Fixing { .. }
                | ItemPhase::Done { .. } => None,
            })
            .ok_or_else(|| OwnerError::LostTeam { team: team.clone() })
    }

    /// Loads the stage questions of every team's lead from their files after a restart, and applies the answers that
    /// were given but not applied before it.
    ///
    /// # Errors
    /// [`OwnerError`] when a team has no lead, a file cannot be read, or an answer cannot be applied.
    pub(in crate::daemon::owner) async fn recover_stage_questions(&mut self) -> Result<(), OwnerError> {
        let teams: Vec<TeamId> = self.parts.state.teams().iter().map(|team| team.id().clone()).collect();
        for team in teams {
            let lead = self.lead_of(&team)?;
            let questions = self.parts.store.load_stage_questions(&lead.task).await?;
            let pending: Vec<StageQuestion> = questions
                .iter()
                .filter(|question| question.state != StageQuestionState::Waiting && !question.applied)
                .cloned()
                .collect();
            self.watch.stage_questions.insert(lead.task.clone(), questions);
            for question in pending {
                let located = self.locate(&lead.task)?;
                self.apply_stage_answer(&located, &lead.task, question).await?;
            }
        }
        Ok(())
    }
}
