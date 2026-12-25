//! The human's answer to a failed `after_pr_merged` check with `on_fail = "ask_human"`: `a` runs the failed checks
//! again, `b` does nothing, `c <text>` starts a follow-up team with the text as its task list. The questions are kept
//! in `after-merge-questions.json` beside the task's other question files. A failure waits as `deferred` while its
//! lead runs or has another question open, so none is lost.

use std::num::NonZeroU32;

use agent_core::config::{CheckName, OnFail, StageCheck, StageName};
use agent_core::decide::acceptance::{AcceptanceAnswer, acceptance_answer};
use agent_core::ids::{TaskId, TeamId};
use agent_core::log::LogEvent;
use agent_core::prompt::{TeamPrompt, Variables};
use agent_core::questions::{Entry, QuestionsFile, Verdict};
use agent_core::state::{
    AfterMergeQuestion, AfterMergeQuestionState, CommitId, PrNumber, StageCheckOutcome, StageCheckRecord, Timestamp,
};
use agent_core::status::TaskStatus;
use agent_runtime::process::error_chain;

use super::{Owner, OwnerError, PendingStageObservation};
use crate::daemon::owner::start::next_number;
use crate::daemon::owner::{Asked, QuestionOrigin};
use crate::daemon::questions::{self, Judgement};

/// Whether the after-merge check `check` asks the human when it fails: an `ask_human` check does, and so does a
/// `follow_up_task` check of a follow-up team, which starts no team of its own (never a chain of follow-ups).
pub(super) fn asks_human(check: &StageCheck, follow_up_team: bool) -> bool {
    check.on_fail() == OnFail::AskHuman || (follow_up_team && check.on_fail() == OnFail::FollowUpTask)
}

impl Owner {
    /// The after-merge question `number` of `task` that waits for the human's answer.
    fn waiting_after_merge(&self, task: &TaskId, number: NonZeroU32) -> Option<&AfterMergeQuestion> {
        self.watch
            .after_merge_questions
            .get(task)?
            .iter()
            .find(|question| question.state == AfterMergeQuestionState::Waiting && question.number == number)
    }

    /// Whether question `number` of `task` is an after-merge question waiting for the human's answer.
    pub(in crate::daemon::owner) fn after_merge_question_waits(&self, task: &TaskId, number: NonZeroU32) -> bool {
        self.waiting_after_merge(task, number).is_some()
    }

    /// Keeps the failed `ask_human` checks `checks` of merged pull request `pr` at `commit` as a question of `task`,
    /// then asks it when the lead can take it. A failure of a check already kept for the same pull request and commit
    /// joins that question. A failure that arrives after the question was asked, or after it was dismissed, is appended
    /// to its `checks` and told to the human once as a notice; the names kept there are not told again.
    ///
    /// # Errors
    /// [`OwnerError`] when the sidecar cannot be written or the question cannot be asked.
    pub(super) async fn keep_after_merge_question(
        &mut self,
        task: &TaskId,
        team: &TeamId,
        publisher: &TaskId,
        pr: PrNumber,
        commit: &CommitId,
        checks: Vec<CheckName>,
    ) -> Result<(), OwnerError> {
        let mut questions = self.watch.after_merge_questions.get(task).cloned().unwrap_or_default();
        let mut unseen = Vec::new();
        let mut changed = true;
        match questions
            .iter_mut()
            .find(|question| question.pr == pr && question.commit == *commit)
        {
            Some(existing) => {
                let added: Vec<CheckName> = checks
                    .into_iter()
                    .filter(|check| !existing.checks.contains(check))
                    .collect();
                changed = !added.is_empty();
                existing.checks.extend(added.iter().cloned());
                // A deferred question is written later and names the check; any other state has its text out.
                if existing.state != AfterMergeQuestionState::Deferred {
                    unseen = added;
                }
            }
            None => questions.push(AfterMergeQuestion {
                number: NonZeroU32::MIN,
                team: team.clone(),
                publisher: publisher.clone(),
                pr,
                commit: commit.clone(),
                checks,
                state: AfterMergeQuestionState::Deferred,
                follow_up_text: None,
                refusal: None,
            }),
        }
        if changed {
            // Told before the entry is written: a crash in between tells again after the restart, never nobody.
            self.tell_unseen_after_merge_failures(team, publisher, pr, commit, &unseen)
                .await?;
            self.put_after_merge_questions(task, questions).await?;
        }
        self.ask_deferred_after_merge(task).await
    }

    /// Tells the human, as a `notify` check's failure is told, of the failures of the checks `unseen` of `publisher` at
    /// `commit`: they joined a question whose text does not name them.
    async fn tell_unseen_after_merge_failures(
        &mut self,
        team: &TeamId,
        publisher: &TaskId,
        pr: PrNumber,
        commit: &CommitId,
        unseen: &[CheckName],
    ) -> Result<(), OwnerError> {
        if unseen.is_empty() {
            return Ok(());
        }
        let records: Vec<StageCheckRecord> = self
            .parts
            .store
            .load_stage_records(publisher)
            .await?
            .into_iter()
            .filter(|record| {
                record.stage == StageName::AfterPrMerged && record.commit == *commit && unseen.contains(&record.check)
            })
            .collect();
        self.notify_stage_failures(team, publisher, pr, &records)
    }

    /// Whether `team` must stay open for an after-merge question: one waits for the human's answer, or an
    /// `ask_human` after-merge check, or a `follow_up_task` check whose refusal would ask one, is still running. The lead
    /// of such a team is the one that answers,
    /// so the team is not closed under it. A team without such a check closes as before.
    pub(in crate::daemon::owner) fn after_merge_question_open(&self, team: &TeamId) -> bool {
        let asked = self.watch.after_merge_questions.values().any(|questions| {
            questions.iter().any(|question| {
                question.team == *team
                    && !matches!(
                        question.state,
                        AfterMergeQuestionState::Dismissed
                            | AfterMergeQuestionState::FollowUp
                            | AfterMergeQuestionState::Started
                    )
            })
        });
        // A follow-up start still being answered keeps the source team open: its refusal is a question of this lead.
        let starting = self
            .watch
            .after_merge_follow_ups_pending
            .keys()
            .any(|(source, _, _)| source == team);
        if asked || starting {
            return true;
        }
        // An agent check of the after-merge stage is out with the pool: its record is still missing, so the team stays
        // open until the check settles. A command check runs within the look that starts it and needs no such wait.
        if self.stage_agents.has_pending(team, Some(StageName::AfterPrMerged)) {
            return true;
        }
        if self
            .watch
            .stage_observations
            .iter()
            .any(|((_, stage, _, _), p)| p.team == *team && *stage == StageName::AfterPrMerged)
        {
            return true;
        }
        // A team without a lead has no task to ask a question of, so there is nothing to wait for.
        let Ok(lead) = self.lead_of(team) else {
            return false;
        };
        // The after-merge job of a pull request runs under the task that published it, which is one of the team's tasks.
        let tasks: Vec<TaskId> = self
            .parts
            .state
            .team(team)
            .map(|found| {
                found
                    .crew()
                    .roster()
                    .into_iter()
                    .map(|(_, member)| member.task().clone())
                    .collect()
            })
            .unwrap_or_default();
        let running = self
            .watch
            .stage_runs
            .iter()
            .any(|(task, stage, _)| tasks.contains(task) && *stage == StageName::AfterPrMerged);
        let follow_up_team = self.is_follow_up_team(team);
        running
            && self
                .stage_checks(team, &lead.repo, StageName::AfterPrMerged)
                .iter()
                .any(|check| {
                    asks_human(check, follow_up_team)
                        || check.on_fail() == OnFail::FollowUpTask
                        || check.observe_minutes().is_some()
                })
    }

    /// Asks the first deferred after-merge question of `task` when the lead is at rest and has no other question
    /// open; otherwise the question keeps waiting for a later look.
    ///
    /// # Errors
    /// [`OwnerError`] when the question cannot be written, recorded or asked, or the failed records cannot be read.
    pub(in crate::daemon::owner) async fn ask_deferred_after_merge(&mut self, task: &TaskId) -> Result<(), OwnerError> {
        let Some(questions) = self.watch.after_merge_questions.get(task) else {
            return Ok(());
        };
        let waiting = questions
            .iter()
            .any(|question| question.state == AfterMergeQuestionState::Waiting);
        let Some(mut question) = questions
            .iter()
            .find(|question| question.state == AfterMergeQuestionState::Deferred)
            .cloned()
        else {
            return Ok(());
        };
        // A lead that is done, failed, stopped or paused takes no question: the failure waits for a lead that can.
        let can_take = self.parts.state.find_task(task).is_some_and(|found| {
            matches!(
                found.member.status(),
                TaskStatus::Running | TaskStatus::Waiting | TaskStatus::Queued
            )
        });
        if waiting || !can_take || self.open_acceptance_question(task).is_some() || self.lead_is_busy(task) {
            return Ok(());
        }
        let now = Timestamp::now(&self.parts.clock)?;
        let number =
            next_number(&self.member_mut(task)?.1).ok_or_else(|| OwnerError::QuestionNumbers { task: task.clone() })?;
        let records = self.parts.store.load_stage_records(&question.publisher).await?;
        let failed: Vec<StageCheckRecord> = records
            .into_iter()
            .filter(|record| {
                record.stage == StageName::AfterPrMerged
                    && record.commit == question.commit
                    && record.outcome != StageCheckOutcome::Passed
                    && question.checks.contains(&record.check)
            })
            .collect();
        let checks_text = if failed.is_empty() {
            let lines: Vec<_> = question.checks.iter().map(|check| format!("- {check}")).collect();
            lines.join("\n")
        } else {
            self.acceptance_checks_text(&failed).await
        };
        // A follow-up that could not start is told in the question, with its refusal, under the failed checks.
        let checks_text = match &question.refusal {
            Some(refusal) => format!("{checks_text}\n\nThe follow-up task could not start: {refusal}"),
            None => checks_text,
        };
        let values = Variables::new()
            .with("task", task.as_str())?
            .with("team", question.team.as_str())?
            .with("pr", question.pr.to_string())?
            .with("commit", question.commit.as_str())?
            .with("checks", checks_text)?;
        let text = self
            .parts
            .team_texts
            .render(TeamPrompt::NoticeAfterMergeQuestion, &values)?;
        self.write_question_rendered(task, &text, number, now).await?;
        question.number = number;
        question.state = AfterMergeQuestionState::Waiting;
        self.replace_after_merge(task, question.clone()).await?;
        let located = self.locate(task)?;
        let mut events = Vec::new();
        let (status, notice) = match self
            .ask(task, &located, now, &mut events, QuestionOrigin::Harness)
            .await?
        {
            Asked::Recorded(_) => (TaskStatus::Questions, None),
            Asked::Unusable { notice, .. } => {
                // As the acceptance question does: an unusable question is not kept, so no look asks it again.
                // A restart finds the failure again in its records.
                let remaining: Vec<AfterMergeQuestion> = self
                    .watch
                    .after_merge_questions
                    .get(task)
                    .map(|list| {
                        list.iter()
                            .filter(|entry| !(entry.pr == question.pr && entry.commit == question.commit))
                            .cloned()
                            .collect()
                    })
                    .unwrap_or_default();
                self.put_after_merge_questions(task, remaining).await?;
                (TaskStatus::Failed, Some(notice))
            }
        };
        let team = question.team.clone();
        match self.member_mut(task)?.1.status() {
            TaskStatus::Running | TaskStatus::Waiting => self.move_to(task, &team, status, &mut events)?,
            TaskStatus::Queued => {
                self.move_to(task, &team, TaskStatus::Running, &mut events)?;
                self.move_to(task, &team, status, &mut events)?;
            }
            TaskStatus::Stopped
            | TaskStatus::Questions
            | TaskStatus::Paused
            | TaskStatus::Failed
            | TaskStatus::Done => {}
        }
        self.commit(task, &located, now, events, notice).await
    }

    /// Asks the deferred after-merge questions of every lead of `team` that can take one now; called at each look at
    /// the team, so that a question waits no longer than the lead's own work.
    ///
    /// # Errors
    /// [`OwnerError`] when a question cannot be asked.
    pub(in crate::daemon::owner) async fn ask_deferred_after_merge_for_team(
        &mut self,
        team: &TeamId,
    ) -> Result<(), OwnerError> {
        // A rerun the gate refused stays `RunAgain`; each look queues it again. A rerun already in flight is
        // a no-op: the stage runs are deduplicated.
        let refused: Vec<AfterMergeQuestion> = self
            .watch
            .after_merge_questions
            .values()
            .flatten()
            .filter(|question| question.team == *team && question.state == AfterMergeQuestionState::RunAgain)
            .cloned()
            .collect();
        for question in refused {
            self.apply_after_merge_rerun(question).await?;
        }
        let tasks: Vec<TaskId> = self
            .watch
            .after_merge_questions
            .iter()
            .filter(|(_, questions)| questions.iter().any(|question| question.team == *team))
            .map(|(task, _)| task.clone())
            .collect();
        for task in tasks {
            self.ask_deferred_after_merge(&task).await?;
        }
        Ok(())
    }

    /// Applies the human's answer `file` to after-merge question `number` of `task`: `a` starts the rerun of the failed
    /// checks and keeps the entry until its records arrive, `b` dismisses the question and keeps it so, `c <text>` keeps
    /// the text for the follow-up team that [`Owner::start_after_merge_answer`] starts. An answer that is none of these
    /// changes nothing.
    ///
    /// # Errors
    /// [`OwnerError`] when the sidecar cannot be written or the rerun cannot be started.
    pub(in crate::daemon::owner) async fn settle_after_merge_answer(
        &mut self,
        task: &TaskId,
        number: NonZeroU32,
        file: &QuestionsFile,
    ) -> Result<(), OwnerError> {
        let Some(question) = self.waiting_after_merge(task, number).cloned() else {
            return Ok(());
        };
        let answer = match file.entries().first().and_then(Entry::verdict) {
            Some(Verdict::Own(own)) => acceptance_answer(own.as_str()),
            Some(Verdict::Accept) | None => None,
        };
        if answer.is_some()
            && let Some(lead) = self.lead_or_log(&question.team)
        {
            // A refusal kept beside the question is told with its answer: the human answers the question, and the
            // refusal is what the answer leaves open.
            let now = Timestamp::now(&self.parts.clock)?;
            self.tell_after_merge_refusal(&lead, &question, &question.checks, true, now);
        }
        match answer {
            Some(AcceptanceAnswer::RunAgain) => {
                let question = AfterMergeQuestion {
                    state: AfterMergeQuestionState::RunAgain,
                    ..question
                };
                self.replace_after_merge(task, question.clone()).await?;
                self.apply_after_merge_rerun(question).await
            }
            Some(AcceptanceAnswer::Accept) => self.dismiss_after_merge(task, &question).await,
            Some(AcceptanceAnswer::Comment(text)) => {
                let question = AfterMergeQuestion {
                    state: AfterMergeQuestionState::FollowUp,
                    follow_up_text: Some(text),
                    ..question
                };
                self.replace_after_merge(task, question.clone()).await?;
                Box::pin(self.start_after_merge_answer(&question)).await
            }
            None => Ok(()),
        }
    }

    /// Starts the rerun of the failed checks of `question`. The entry stays in the sidecar as `RunAgain` until the
    /// rerun's records arrive ([`Self::finish_after_merge_rerun`]): a restart before that cancels the job, and the
    /// restart recovery then runs the rerun again.
    async fn apply_after_merge_rerun(&mut self, question: AfterMergeQuestion) -> Result<(), OwnerError> {
        let lead = self.lead_of(&question.team)?;
        let configured = self.stage_checks(&question.team, &lead.repo, StageName::AfterPrMerged);
        if !question
            .checks
            .iter()
            .any(|name| configured.iter().any(|check| check.name() == name))
        {
            // None of the question's checks is configured any more: there is nothing to run, and the entry would
            // keep the team open for ever.
            return self.drop_after_merge(&lead.task, &question).await;
        }
        let publisher = self.publisher_of(&question.team, &question.publisher)?;
        let observations = self.parts.store.load_observations(&publisher.task).await?;
        let observing: Vec<_> = observations
            .iter()
            .filter(|entry| {
                entry.stage == StageName::AfterPrMerged
                    && entry.commit == question.commit
                    && question.checks.contains(&entry.check)
            })
            .collect();
        if !observing.is_empty() {
            // The rerun is already observing: its later tries come from the observation's next try, not from
            // another look at this sidecar entry.
            let now = Timestamp::now(&self.parts.clock)?;
            for entry in observing {
                self.watch
                    .stage_observations
                    .entry((
                        publisher.task.clone(),
                        entry.stage,
                        entry.commit.clone(),
                        entry.check.clone(),
                    ))
                    .or_insert(PendingStageObservation {
                        team: question.team.clone(),
                        pr: Some(question.pr),
                        next_try: now,
                    });
            }
            return Ok(());
        }
        if !self
            .start_after_merge_rerun(
                &question.team,
                &publisher,
                question.pr,
                &question.commit,
                &question.checks,
            )
            .await
        {
            // Refused for now: the entry stays `RunAgain`, and the next look of the team starts the rerun again.
            return Ok(());
        }
        Ok(())
    }

    /// Drops the `RunAgain` entry of `pr` at `commit` from the sidecar of `task`, once the rerun's records are in.
    pub(super) async fn finish_after_merge_rerun(
        &mut self,
        task: &TaskId,
        pr: PrNumber,
        commit: &CommitId,
    ) -> Result<(), OwnerError> {
        let running = self.watch.after_merge_questions.get(task).and_then(|list| {
            list.iter()
                .find(|entry| {
                    entry.pr == pr && &entry.commit == commit && entry.state == AfterMergeQuestionState::RunAgain
                })
                .cloned()
        });
        match running {
            Some(question) => self.drop_after_merge(task, &question).await,
            None => Ok(()),
        }
    }

    /// Drops `question` from the sidecar of `task` and asks the next deferred question of it.
    async fn drop_after_merge(&mut self, task: &TaskId, question: &AfterMergeQuestion) -> Result<(), OwnerError> {
        let questions: Vec<AfterMergeQuestion> = self
            .watch
            .after_merge_questions
            .get(task)
            .map(|list| {
                list.iter()
                    .filter(|entry| !(entry.pr == question.pr && entry.commit == question.commit))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        self.put_after_merge_questions(task, questions).await?;
        self.ask_deferred_after_merge(task).await
    }

    /// Keeps `question` as dismissed in the sidecar of `task`, so that a restart does not ask its failure again, and
    /// asks the next deferred question of `task`.
    async fn dismiss_after_merge(&mut self, task: &TaskId, question: &AfterMergeQuestion) -> Result<(), OwnerError> {
        let dismissed = AfterMergeQuestion {
            state: AfterMergeQuestionState::Dismissed,
            ..question.clone()
        };
        self.replace_after_merge(task, dismissed).await?;
        self.ask_deferred_after_merge(task).await
    }

    /// Keeps the failed `ask_human` checks among `records` of merged pull request `pr` at `commit` as questions of the
    /// lead, unless the sidecar already holds a question or a dismissal for that pull request and commit. A failure
    /// whose question was not written before a restart is found here again, from its records.
    ///
    /// # Errors
    /// [`OwnerError`] when the team has no lead or the question cannot be kept or asked.
    pub(in crate::daemon::owner) async fn reconcile_after_merge_failures(
        &mut self,
        team: &TeamId,
        publisher: &TaskId,
        pr: PrNumber,
        commit: &CommitId,
        records: &[StageCheckRecord],
    ) -> Result<(), OwnerError> {
        let Ok(lead) = self.lead_of(team) else {
            // A team without a lead has no task to ask: its failures wait, and startup recovery goes on.
            tracing::warn!(event = LogEvent::GateCannotStart.as_str(), team = %team, "the after-merge failures of a team without a lead are not kept");
            return Ok(());
        };
        let checks = self.stage_checks(team, &lead.repo, StageName::AfterPrMerged);
        let follow_up_team = self.is_follow_up_team(team);
        let names: Vec<CheckName> = records
            .iter()
            .filter(|record| {
                record.stage == StageName::AfterPrMerged
                    && record.commit == *commit
                    && record.outcome != StageCheckOutcome::Passed
                    && checks
                        .iter()
                        .any(|check| check.name() == &record.check && asks_human(check, follow_up_team))
            })
            .map(|record| record.check.clone())
            .collect();
        if names.is_empty() {
            return Ok(());
        }
        self.keep_after_merge_question(&lead.task, team, publisher, pr, commit, names)
            .await
    }

    /// Replaces the question of `question`'s pull request and commit in the sidecar of `task` with `question`.
    async fn replace_after_merge(&mut self, task: &TaskId, question: AfterMergeQuestion) -> Result<(), OwnerError> {
        let mut questions = self.watch.after_merge_questions.get(task).cloned().unwrap_or_default();
        for entry in &mut questions {
            if entry.pr == question.pr && entry.commit == question.commit {
                *entry = question.clone();
            }
        }
        self.put_after_merge_questions(task, questions).await
    }

    /// Writes `questions` as the sidecar of `task` and keeps them in the watch; an empty list removes the sidecar.
    pub(super) async fn put_after_merge_questions(
        &mut self,
        task: &TaskId,
        questions: Vec<AfterMergeQuestion>,
    ) -> Result<(), OwnerError> {
        self.parts.store.save_after_merge_questions(task, &questions).await?;
        if questions.is_empty() {
            self.watch.after_merge_questions.remove(task);
        } else {
            self.watch.after_merge_questions.insert(task.clone(), questions);
        }
        Ok(())
    }

    /// Recovers the after-merge questions after a restart: a waiting question is settled when its answer is in its
    /// file, an answer `a` is rerun, and deferred questions are asked as soon as their lead can take them.
    ///
    /// # Errors
    /// [`OwnerError`] when a sidecar cannot be read or written, or a question cannot be asked.
    pub(in crate::daemon::owner) async fn recover_after_merge_questions(&mut self) -> Result<(), OwnerError> {
        let tasks: Vec<TaskId> = self
            .parts
            .state
            .teams()
            .iter()
            .flat_map(|team| {
                team.crew()
                    .roster()
                    .into_iter()
                    .map(|(_, member)| member.task().clone())
            })
            .collect();
        for task in tasks {
            let questions = self.parts.store.load_after_merge_questions(&task).await?;
            if questions.is_empty() {
                continue;
            }
            self.watch.after_merge_questions.insert(task.clone(), questions.clone());
            for question in questions {
                match question.state {
                    AfterMergeQuestionState::Deferred
                    | AfterMergeQuestionState::Dismissed
                    | AfterMergeQuestionState::Started => {}
                    AfterMergeQuestionState::Waiting => self.reconcile_waiting_after_merge(&task, question).await?,
                    AfterMergeQuestionState::RunAgain => self.apply_after_merge_rerun(question).await?,
                    AfterMergeQuestionState::FollowUp => Box::pin(self.start_after_merge_answer(&question)).await?,
                }
            }
            self.ask_deferred_after_merge(&task).await?;
        }
        Ok(())
    }

    /// Reconciles a waiting after-merge question with the lead's record of it and with its file.
    async fn reconcile_waiting_after_merge(
        &mut self,
        task: &TaskId,
        question: AfterMergeQuestion,
    ) -> Result<(), OwnerError> {
        let open = self.parts.state.find_task(task).and_then(|found| {
            found
                .member
                .questions()
                .iter()
                .find(|asked| asked.number() == question.number)
                .map(agent_core::state::Question::is_open)
        });
        let Some(open) = open else {
            // The lead has no such question: the failure waits again as a deferred question, not dropped.
            let deferred = AfterMergeQuestion {
                number: NonZeroU32::MIN,
                state: AfterMergeQuestionState::Deferred,
                ..question
            };
            return self.replace_after_merge(task, deferred).await;
        };
        if open {
            // The lead's question is still open: the answer in its file is recorded by the adoption of the open
            // questions, which settles this entry through the same path as a live answer.
            return Ok(());
        }
        let path = self.parts.store.home().questions_file(task, question.number);
        match questions::read(&path).await {
            Ok(loaded) if matches!(questions::judge(&loaded.file), Judgement::Answered) => {
                self.settle_after_merge_answer(task, question.number, &loaded.file)
                    .await
            }
            Ok(_) => Ok(()),
            Err(problem) => {
                tracing::warn!(event = LogEvent::QuestionsFileInvalid.as_str(), task = %task, number = question.number.get(), error = %error_chain(&problem), "the file of the after-merge question cannot be read; the question keeps waiting");
                Ok(())
            }
        }
    }
}
