//! The human's answer to a stage question at the fix-pass limit: asked once per tip, kept in `stage-questions.json`.

use std::num::NonZeroU32;

use agent_core::config::StageName;
use agent_core::decide::round::RoundPolicy;
use agent_core::decide::security::answer_allows;
use agent_core::ids::{ItemId, TaskId, TeamId};
use agent_core::log::LogEvent;
use agent_core::prompt::{AutopilotPrompt, Variables};
use agent_core::protocol::EventKind;
use agent_core::questions::{Entry, QuestionsFile};
use agent_core::review_findings::Report;
use agent_core::state::{
    CommitId, ItemPhase, PullRequest, StageCheckRecord, StageQuestion, StageQuestionState, Timestamp,
};
use agent_core::status::ItemStatus;
use agent_core::status::TaskStatus;

use agent_runtime::process::error_chain;

use super::stages::StageSendBack;
use super::{Lead, Owner, OwnerError, Pulls};
use crate::daemon::owner::Located;
use crate::daemon::owner::start::next_number;
use crate::daemon::owner::teams::Look;
use crate::daemon::owner::{Asked, QuestionOrigin};
use crate::daemon::questions::{self, Judgement};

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

    /// Writes the question of `held` to its lead task and waits; asked once for each task and tip.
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
        // A lead that still runs keeps its status until its run ends: the question waits for a later look.
        if self.member_mut(task)?.1.status() == TaskStatus::Running {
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
        self.store_stage_question(task, question).await?;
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

    /// Whether the question `number` of `task` is a stage question still waiting for its answer.
    pub(in crate::daemon::owner) fn stage_question_waits(&self, task: &TaskId, number: NonZeroU32) -> bool {
        self.stage_question_numbered(task, number)
            .is_some_and(|question| question.state == StageQuestionState::Waiting)
    }

    /// Returns the lead that was asked a stage question to waiting, with no run: the answer is applied by the team's
    /// next look, the way a lead's run that ended waits for its item. Goes through `Queued` and `Running` in one step
    /// (the table has no `Questions -> Waiting`), so that the scheduler never sees the queued lead.
    ///
    /// # Errors
    /// [`OwnerError`] when the task is gone or a transition is refused.
    pub(in crate::daemon::owner) fn wait_after_stage_answer(
        &mut self,
        task: &TaskId,
        located: &Located,
        events: &mut Vec<EventKind>,
    ) -> Result<(), OwnerError> {
        self.move_to(task, &located.team, TaskStatus::Queued, events)?;
        self.move_to(task, &located.team, TaskStatus::Running, events)?;
        self.move_maybe_idle(task, &located.team, TaskStatus::Waiting, None, events)
    }

    /// Keeps `question` in place of the one with its number, and writes the list; memory changes after the file.
    ///
    /// # Errors
    /// [`OwnerError`] when the file cannot be written.
    async fn store_stage_question(&mut self, task: &TaskId, question: StageQuestion) -> Result<(), OwnerError> {
        let mut questions = self.watch.stage_questions.get(task).cloned().unwrap_or_default();
        match questions.iter_mut().find(|kept| kept.number == question.number) {
            Some(kept) => *kept = question,
            None => questions.push(question),
        }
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

    /// Records the human's answer `file` to the stage question `number` of `task` for all its items, then applies it.
    /// An answer given before is left as it is.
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
        self.store_stage_question(task, answered.clone()).await?;
        self.apply_stage_answer(located, task, answered).await
    }

    /// Applies the answer of `question` once: a refusal renews the items' allowance and sends them back. A refusal
    /// whose items did not all go back stays unapplied; the merge path applies it again.
    pub(super) async fn apply_stage_answer(
        &mut self,
        located: &Located,
        task: &TaskId,
        question: StageQuestion,
    ) -> Result<(), OwnerError> {
        if question.applied {
            return Ok(());
        }
        if question.state == StageQuestionState::Refused
            && !self.send_back_refused_stage(located, task, &question).await?
        {
            return Ok(());
        }
        let applied = StageQuestion {
            applied: true,
            ..question
        };
        self.store_stage_question(task, applied).await
    }

    /// Renews the fix-pass allowance of the items of a refused stage question and sends them back with its findings.
    /// Only the items still approved on the question's pull request and tip are renewed, so a replay after a restart
    /// renews nothing again; an item that does not go back keeps its allowance. Returns whether every item went back.
    async fn send_back_refused_stage(
        &mut self,
        located: &Located,
        task: &TaskId,
        question: &StageQuestion,
    ) -> Result<bool, OwnerError> {
        let team = &located.team;
        let policy = self
            .parts
            .state
            .team(team)
            .map(|found| RoundPolicy::new(found.merge(), self.parts.settings.config_for(found.repo()).review()))
            .ok_or_else(|| OwnerError::LostTeam { team: team.clone() })?;
        let pending = self.pending_refusal(team, question)?;
        // The task that asked the question published the pull request: its review names it, in a per-item team too.
        let publisher = self.publisher_of(team, task)?;
        let mut started = Vec::new();
        for (id, pr) in &pending {
            let before = self.set_extra_fix_passes(team, *id, |extra| extra.saturating_add(policy.fix_passes))?;
            match self.send_back_for_stage(team, *id, &publisher, pr, &question.report)? {
                StageSendBack::Started => started.push(*id),
                StageSendBack::Limit | StageSendBack::NoMember => {
                    if let Some(before) = before {
                        self.set_extra_fix_passes(team, *id, |_| before)?;
                    }
                }
            }
        }
        if started.is_empty() {
            return Ok(pending.is_empty());
        }
        let all_went_back = started.len() == pending.len();
        let mut look = Look {
            changed: true,
            ..Look::default()
        };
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
        self.finish_look(team, look).await?;
        Ok(all_went_back)
    }

    /// The items of `question` still approved on its pull request and tip, with their pull request.
    fn pending_refusal(
        &self,
        team: &TeamId,
        question: &StageQuestion,
    ) -> Result<Vec<(ItemId, PullRequest)>, OwnerError> {
        let found = self
            .parts
            .state
            .team(team)
            .ok_or_else(|| OwnerError::LostTeam { team: team.clone() })?;
        Ok(question
            .items
            .iter()
            .filter_map(|id| {
                let item = found.item(*id)?;
                let ItemPhase::Approved { pr, .. } = item.phase() else {
                    return None;
                };
                // An item with no recorded security check has no tip of its own to compare with.
                let same_tip = item.security.as_ref().is_none_or(|check| check.tip == question.tip);
                // A review of a newer tip than the refused one makes the refusal's findings stale.
                let reviewed = item
                    .findings()
                    .and_then(|ledger| ledger.verification())
                    .and_then(|context| context.reviewed_head.as_ref());
                let same_review = reviewed.is_none_or(|head| *head == question.tip);
                (pr.number == question.pr && same_tip && same_review).then(|| (*id, pr.clone()))
            })
            .collect())
    }

    /// Sets the extra fix passes of item `id` to what `change` makes of them; returns what they were before, or `None`
    /// when the item has no verification context, which has no allowance to change.
    fn set_extra_fix_passes(
        &mut self,
        team: &TeamId,
        id: ItemId,
        change: impl FnOnce(u32) -> u32,
    ) -> Result<Option<u32>, OwnerError> {
        let mut team_mut = self
            .parts
            .state
            .team_mut(team)
            .ok_or_else(|| OwnerError::LostTeam { team: team.clone() })?;
        let mut item = team_mut.item_mut(id).ok_or_else(|| OwnerError::LostItem {
            team: team.clone(),
            item: id,
        })?;
        let Some(context) = item.findings_mut().and_then(|ledger| ledger.verification_mut()) else {
            return Ok(None);
        };
        let before = context.extra_fix_passes;
        context.extra_fix_passes = change(before);
        Ok(Some(before))
    }

    /// Loads the stage questions of every team's lead after a restart. A question still waiting is reconciled with
    /// its task first; then the answers not yet applied are applied.
    ///
    /// # Errors
    /// [`OwnerError`] when a team has no lead, a file cannot be read or written, or an answer cannot be applied.
    pub(in crate::daemon::owner) async fn recover_stage_questions(&mut self) -> Result<(), OwnerError> {
        // A question is kept by the task that asked it: the lead, or the member that published the pull request.
        let tasks: Vec<TaskId> = self
            .parts
            .state
            .teams()
            .iter()
            .flat_map(|team| team.crew().roster().into_iter().map(|(_, member)| member.task().clone()))
            .collect();
        for task in tasks {
            let questions = self.parts.store.load_stage_questions(&task).await?;
            self.watch.stage_questions.insert(task.clone(), questions.clone());
            for question in questions {
                let located = self.locate(&task)?;
                if question.state == StageQuestionState::Waiting {
                    self.reconcile_waiting_question(&located, &task, question).await?;
                } else if !question.applied {
                    self.apply_stage_answer(&located, &task, question).await?;
                }
            }
        }
        Ok(())
    }

    /// Reconciles a question still marked waiting with the lead's own record of it, which may be newer: settles it
    /// from its questions file when the lead's question is answered there, drops it when the lead never recorded it
    /// (so the check asks again), and keeps it while the question is open.
    async fn reconcile_waiting_question(
        &mut self,
        located: &Located,
        task: &TaskId,
        question: StageQuestion,
    ) -> Result<(), OwnerError> {
        let asked = self.parts.state.find_task(task).and_then(|found| {
            found
                .member
                .questions()
                .iter()
                .find(|asked| asked.number() == question.number)
                .map(agent_core::state::Question::is_open)
        });
        match asked {
            None => self.forget_stage_question(task, question.number).await,
            Some(true) => Ok(()),
            Some(false) => {
                let path = self.parts.store.home().questions_file(task, question.number);
                match questions::read(&path).await {
                    Ok(loaded) if matches!(questions::judge(&loaded.file), Judgement::Answered) => {
                        self.settle_stage_answer(located, task, question.number, &loaded.file)
                            .await
                    }
                    Ok(_) => {
                        tracing::warn!(event = LogEvent::QuestionsFileInvalid.as_str(), task = %task, number = question.number.get(), "the answered question has no answer in its file; the stage question keeps waiting");
                        Ok(())
                    }
                    Err(problem) => {
                        tracing::warn!(event = LogEvent::QuestionsFileInvalid.as_str(), task = %task, number = question.number.get(), error = %error_chain(&problem), "the file of the answered question cannot be read; the stage question keeps waiting");
                        Ok(())
                    }
                }
            }
        }
    }

    /// Drops the stage question `number` of `task`, which the lead never recorded, so that the check asks again.
    async fn forget_stage_question(&mut self, task: &TaskId, number: NonZeroU32) -> Result<(), OwnerError> {
        let mut questions = self.watch.stage_questions.get(task).cloned().unwrap_or_default();
        questions.retain(|kept| kept.number != number);
        self.parts.store.save_stage_questions(task, &questions).await?;
        self.watch.stage_questions.insert(task.clone(), questions);
        Ok(())
    }
}
