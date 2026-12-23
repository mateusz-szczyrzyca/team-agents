//! The failed `after_pr_merged` checks of a merged pull request, by their `on_fail`: `notify` tells the human, `ask_human`
//! asks the lead of the team (run again, nothing to do, or a follow-up with the human's text), and `follow_up_task`
//! starts a follow-up team. The question waits in its team until its answer is applied.

use std::num::NonZeroU32;

use agent_core::config::{CheckName, OnFail, StageName};
use agent_core::decide::acceptance::{AcceptanceAnswer, acceptance_answer};
use agent_core::ids::{TaskId, TeamId};
use agent_core::log::LogEvent;
use agent_core::prompt::{TeamPrompt, Variables};
use agent_core::questions::{Entry, QuestionsFile, Verdict};
use agent_core::state::{AfterMergeQuestion, CommitId, PrNumber, StageCheckOutcome, StageCheckRecord, Timestamp};
use agent_core::status::TaskStatus;
use agent_runtime::process::error_chain;

use super::follow_up::FollowUpList;
use super::{Lead, Owner, OwnerError};
use crate::daemon::gate::RunAgain;
use crate::daemon::owner::start::next_number;
use crate::daemon::owner::teams::Look;
use crate::daemon::owner::{Asked, QuestionOrigin};
use crate::daemon::questions::{self, Judgement};

impl Owner {
    /// Handles the failed records of an `after_pr_merged` job of `pr`: each failed check acts by its `on_fail`. Only one
    /// follow-up team starts per source team, and a failed check of a follow-up team asks the human instead.
    ///
    /// # Errors
    /// [`OwnerError`] when a question or a follow-up start cannot be recorded.
    pub(in crate::daemon::owner) async fn after_merge_failures_done(
        &mut self,
        team: &TeamId,
        task: &TaskId,
        pr: PrNumber,
        records: &[StageCheckRecord],
    ) -> Result<(), OwnerError> {
        self.watch.after_merge_pending.remove(team);
        self.decide_after_merge_failures(team, task, pr, records).await?;
        let mut look = Look {
            changed: true,
            ..Look::default()
        };
        self.close_if_finished(team, &mut look).await?;
        self.finish_look(team, look).await
    }

    /// Acts on the failed records of an `after_pr_merged` job; see [`Self::after_merge_failures_done`].
    ///
    /// # Errors
    /// [`OwnerError`] when a question or a follow-up start cannot be recorded.
    async fn decide_after_merge_failures(
        &mut self,
        team: &TeamId,
        task: &TaskId,
        pr: PrNumber,
        records: &[StageCheckRecord],
    ) -> Result<(), OwnerError> {
        let failed: Vec<StageCheckRecord> = records
            .iter()
            .filter(|record| record.outcome != StageCheckOutcome::Passed)
            .cloned()
            .collect();
        let Some(found) = self.parts.state.team(team) else {
            return self.notify_stage_failures(team, task, pr, &failed);
        };
        let may_follow_up = found.follow_up_of().is_none();
        let repo = found.repo().clone();
        let Ok(lead) = self.lead_of(team) else {
            return self.notify_stage_failures(team, task, pr, &failed);
        };
        let listed = self.stage_checks(team, &repo, StageName::AfterPrMerged);
        let mut notify = Vec::new();
        let mut ask = Vec::new();
        let mut follow = None;
        for record in &failed {
            let on_fail = listed
                .iter()
                .find(|check| check.name() == &record.check)
                .map(|check| (check.on_fail(), check.follow_up().cloned()));
            match on_fail {
                Some((OnFail::AskHuman, _)) => ask.push(record.clone()),
                Some((OnFail::FollowUpTask, _)) if !may_follow_up => ask.push(record.clone()),
                Some((OnFail::FollowUpTask, Some(file))) if follow.is_none() => follow = Some((record.clone(), file)),
                _ => notify.push(record.clone()),
            }
        }
        if !ask.is_empty() {
            self.ask_after_merge_or_notify(team, &lead, pr, &ask, None).await?;
        }
        if let Some((record, file)) = follow {
            if self.follow_up_team_of(team).is_some() {
                notify.push(record);
            } else {
                self.start_follow_up(team, &lead, &failed, &record, &FollowUpList::File(file), Some(pr))
                    .await?;
            }
        }
        self.notify_stage_failures(team, task, pr, &notify)
    }

    /// Asks the lead the question about the `failed` checks of `pr`, or tells the human of them when the lead cannot take
    /// a question now or the team has one already.
    ///
    /// # Errors
    /// [`OwnerError`] when the question cannot be written, kept or asked.
    pub(in crate::daemon::owner) async fn ask_after_merge_or_notify(
        &mut self,
        team: &TeamId,
        lead: &Lead,
        pr: PrNumber,
        failed: &[StageCheckRecord],
        refusal: Option<&str>,
    ) -> Result<(), OwnerError> {
        let free = self
            .parts
            .state
            .team(team)
            .is_some_and(|found| found.after_merge_question().is_none());
        if free && !self.lead_is_busy(&lead.task) && self.open_acceptance_question(&lead.task).is_none() {
            return self.ask_after_merge_question(team, lead, pr, failed, refusal).await;
        }
        self.notify_stage_failures(team, &lead.task, pr, failed)
    }

    /// Writes the after-merge question of `failed` to the lead's task, records it in the team and asks it.
    async fn ask_after_merge_question(
        &mut self,
        team: &TeamId,
        lead: &Lead,
        pr: PrNumber,
        failed: &[StageCheckRecord],
        refusal: Option<&str>,
    ) -> Result<(), OwnerError> {
        let task = &lead.task;
        let Some(first) = failed.first() else {
            return Ok(());
        };
        let commit = first.commit.clone();
        let now = Timestamp::now(&self.parts.clock)?;
        let number =
            next_number(&self.member_mut(task)?.1).ok_or_else(|| OwnerError::QuestionNumbers { task: task.clone() })?;
        let checks = self.acceptance_checks_text(failed).await;
        let checks = match refusal {
            Some(refusal) => {
                format!("{checks}\n\nThe follow-up team that the failed check asked for was not started: {refusal}")
            }
            None => checks,
        };
        let values = Variables::new()
            .with("task", task.as_str())?
            .with("team", team.as_str())?
            .with("pr", pr.to_string())?
            .with("commit", commit.as_str())?
            .with("checks", checks)?;
        let text = self
            .parts
            .team_texts
            .render(TeamPrompt::NoticeAfterMergeQuestion, &values)?;
        self.write_question_rendered(task, &text, number, now).await?;
        let question = AfterMergeQuestion {
            number,
            pr,
            commit,
            checks: failed.iter().map(|record| record.check.clone()).collect(),
        };
        self.record_after_merge_question(team, Some(question))?;
        self.save().await?;
        let located = self.locate(task)?;
        let mut events = Vec::new();
        let (status, notice) = match self
            .ask(task, &located, now, &mut events, QuestionOrigin::Harness)
            .await?
        {
            Asked::Recorded(_) => (TaskStatus::Questions, None),
            Asked::Unusable { notice, .. } => {
                self.clear_after_merge_question(team).await?;
                (TaskStatus::Failed, Some(notice))
            }
        };
        match self.member_mut(task)?.1.status() {
            TaskStatus::Running | TaskStatus::Waiting | TaskStatus::Done => {
                self.move_to(task, team, status, &mut events)?;
            }
            TaskStatus::Queued => {
                self.move_to(task, team, TaskStatus::Running, &mut events)?;
                self.move_to(task, team, status, &mut events)?;
            }
            TaskStatus::Stopped | TaskStatus::Questions | TaskStatus::Paused | TaskStatus::Failed => {}
        }
        self.commit(task, &located, now, events, notice).await
    }

    /// Records `question` as the after-merge question of `team`, or clears it with `None`; a team that is gone is an
    /// error.
    fn record_after_merge_question(
        &mut self,
        team: &TeamId,
        question: Option<AfterMergeQuestion>,
    ) -> Result<(), OwnerError> {
        let mut found = self
            .parts
            .state
            .team_mut(team)
            .ok_or_else(|| OwnerError::LostTeam { team: team.clone() })?;
        found.record_after_merge_question(question);
        Ok(())
    }

    /// Removes the after-merge question of `team` once its answer is applied or it is withdrawn.
    async fn clear_after_merge_question(&mut self, team: &TeamId) -> Result<(), OwnerError> {
        self.record_after_merge_question(team, None)?;
        self.save().await
    }

    /// Whether the after-merge question of `task` is waiting for the answer `number`.
    pub(in crate::daemon::owner) fn after_merge_question_waits(&self, task: &TaskId, number: NonZeroU32) -> bool {
        // A task outside a team has no after-merge question.
        let Ok(located) = self.locate(task) else {
            return false;
        };
        self.parts
            .state
            .team(&located.team)
            .and_then(|team| team.after_merge_question())
            .is_some_and(|question| question.number == number)
    }

    /// Applies the human's answer to the after-merge question `number` of `task`: `a` runs the failed checks again, `b`
    /// does nothing and `c <text>` starts a follow-up team with the text.
    ///
    /// # Errors
    /// [`OwnerError`] when the question cannot be cleared or the follow-up cannot be started.
    pub(in crate::daemon::owner) async fn settle_after_merge_answer(
        &mut self,
        task: &TaskId,
        number: NonZeroU32,
        file: &QuestionsFile,
    ) -> Result<(), OwnerError> {
        let located = self.locate(task)?;
        let Some(question) = self
            .parts
            .state
            .team(&located.team)
            .and_then(|team| team.after_merge_question())
            .cloned()
        else {
            return Ok(());
        };
        if question.number != number {
            return Ok(());
        }
        let answer = match file.entries().first().and_then(Entry::verdict) {
            Some(Verdict::Own(own)) => acceptance_answer(own.as_str()),
            Some(Verdict::Accept) | None => None,
        };
        let Some(answer) = answer else {
            return Ok(());
        };
        // The question is taken out of the team before its answer is applied: an answer is applied once.
        self.clear_after_merge_question(&located.team).await?;
        let lead = self.lead_of(&located.team)?;
        match answer {
            AcceptanceAnswer::RunAgain => {
                self.start_stage_again(
                    &located.team,
                    &lead,
                    question.pr,
                    StageName::AfterPrMerged,
                    Some(&question.commit),
                    RunAgain::Failed,
                )
                .await;
            }
            AcceptanceAnswer::Accept => {}
            AcceptanceAnswer::Comment(text) => {
                let failed = self
                    .failed_stage_records(&lead, StageName::AfterPrMerged, &question.commit, &question.checks)
                    .await?;
                let Some(record) = failed.first().cloned() else {
                    tracing::warn!(event = LogEvent::HistoryRecordIncomplete.as_str(), team = %located.team, task = %task, "the failed records of the after-merge question cannot be found; no follow-up team is started");
                    return Ok(());
                };
                self.start_follow_up(
                    &located.team,
                    &lead,
                    &failed,
                    &record,
                    &FollowUpList::Answer(text),
                    Some(question.pr),
                )
                .await?;
            }
        }
        Ok(())
    }

    /// Settles the after-merge questions of the teams after a restart: an answered question is applied, a question that
    /// the lead no longer has is dropped, and a question still open keeps waiting.
    ///
    /// # Errors
    /// [`OwnerError`] when a question cannot be applied or cleared.
    pub(in crate::daemon::owner) async fn recover_after_merge_questions(&mut self) -> Result<(), OwnerError> {
        let waiting: Vec<(TeamId, AfterMergeQuestion)> = self
            .parts
            .state
            .teams()
            .iter()
            .filter_map(|team| {
                team.after_merge_question()
                    .map(|question| (team.id().clone(), question.clone()))
            })
            .collect();
        for (team, question) in waiting {
            let lead = self.lead_of(&team)?;
            let asked = self.parts.state.find_task(&lead.task).and_then(|found| {
                found
                    .member
                    .questions()
                    .iter()
                    .find(|asked| asked.number() == question.number)
                    .map(agent_core::state::Question::is_open)
            });
            if asked.is_none() {
                self.clear_after_merge_question(&team).await?;
                continue;
            }
            let path = self.parts.store.home().questions_file(&lead.task, question.number);
            match questions::read(&path).await {
                Ok(loaded) if matches!(questions::judge(&loaded.file), Judgement::Answered) => {
                    self.settle_after_merge_answer(&lead.task, question.number, &loaded.file)
                        .await?;
                }
                Ok(_) => {}
                Err(problem) => {
                    tracing::warn!(event = LogEvent::QuestionsFileInvalid.as_str(), task = %lead.task, number = question.number.get(), error = %error_chain(&problem), "the file of the after-merge question cannot be read; the question keeps waiting");
                }
            }
        }
        Ok(())
    }

    /// The failed records of `stage` at `commit` for the checks `checks`, as the store keeps them.
    ///
    /// # Errors
    /// [`OwnerError`] when the stage records cannot be read.
    pub(in crate::daemon::owner) async fn failed_stage_records(
        &self,
        lead: &Lead,
        stage: StageName,
        commit: &CommitId,
        checks: &[CheckName],
    ) -> Result<Vec<StageCheckRecord>, OwnerError> {
        let records = self.parts.store.load_stage_records(&lead.task).await?;
        Ok(records
            .into_iter()
            .filter(|record| {
                record.stage == stage
                    && record.commit == *commit
                    && record.outcome != StageCheckOutcome::Passed
                    && checks.contains(&record.check)
            })
            .collect())
    }
}
