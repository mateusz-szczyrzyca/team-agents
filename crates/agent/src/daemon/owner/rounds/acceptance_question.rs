//! The human's answer to the acceptance question of a failed `before_task_closes` check: run the failed checks again
//! or accept the team as done, kept in `acceptance-questions.json` next to the stage questions.

use std::num::NonZeroU32;

use agent_core::config::{OnFail, StageName};
use agent_core::decide::acceptance::{AcceptanceAnswer, acceptance_answer};
use agent_core::ids::TaskId;
use agent_core::log::LogEvent;
use agent_core::prompt::{TeamPrompt, Variables};
use agent_core::protocol::AcceptRequest;
use agent_core::questions::{Entry, QuestionsFile, Verdict, quote};
use agent_core::state::{
    Acceptance, AcceptanceQuestion, AcceptanceQuestionState, CommitId, StageCheckOutcome, StageCheckRecord, Team,
    Timestamp,
};
use agent_core::status::TaskStatus;
use agent_runtime::process::error_chain;

use super::follow_up::{FollowUpList, failed_closes};
use super::{Lead, Owner, OwnerError};
use crate::daemon::owner::stage_output::read_log_tail;
use crate::daemon::owner::start::next_number;
use crate::daemon::owner::teams::Look;
use crate::daemon::owner::{Asked, QuestionOrigin};
use crate::daemon::questions::{self, Judgement};

impl Owner {
    /// The acceptance question of `task` that still waits for its answer, if its question is open in the task.
    fn open_acceptance_question(&self, task: &TaskId) -> Option<&AcceptanceQuestion> {
        let question = self.watch.acceptance_questions.get(task)?;
        if !question.is_asked() {
            return None;
        }
        let open = self.parts.state.find_task(task)?.member.open_question()?;
        (open.number() == question.number).then_some(question)
    }

    /// Whether the question `number` of `task` is an acceptance question still waiting for its answer.
    pub(in crate::daemon::owner) fn acceptance_question_waits(&self, task: &TaskId, number: NonZeroU32) -> bool {
        self.watch
            .acceptance_questions
            .get(task)
            .is_some_and(|question| question.is_asked() && question.number == number)
    }

    /// Whether the lead of `task` cannot take an acceptance question now: it runs or has a question open.
    fn lead_is_busy(&self, task: &TaskId) -> bool {
        self.parts.state.find_task(task).is_some_and(|found| {
            matches!(found.member.status(), TaskStatus::Running | TaskStatus::Questions)
                || found.member.open_question().is_some()
        })
    }

    /// Writes the question of a failed `ask_human` acceptance to its lead task and waits; asked once for an open
    /// acceptance question.
    ///
    /// # Errors
    /// [`OwnerError`] when the question cannot be written, kept or asked, or the task is gone.
    pub(super) async fn ask_acceptance_question(
        &mut self,
        team: &agent_core::ids::TeamId,
        lead: &Lead,
        commit: &CommitId,
        failed: &[StageCheckRecord],
        refusal: Option<&str>,
    ) -> Result<(), OwnerError> {
        let task = &lead.task;
        if self.open_acceptance_question(task).is_some() {
            self.watch.acceptance_question_deferred.remove(team);
            return Ok(());
        }
        // A lead that still runs, or has its own question open, keeps its status until that ends: the question waits
        // for a later look. A refusal is kept in a deferred sidecar with no question number reserved.
        if self.lead_is_busy(task) {
            if let Some(refusal) = refusal {
                let question = AcceptanceQuestion {
                    number: NonZeroU32::MIN,
                    team: team.clone(),
                    commit: commit.clone(),
                    checks: failed.iter().map(|record| record.check.clone()).collect(),
                    state: AcceptanceQuestionState::Deferred,
                    applied: false,
                    refusal: Some(refusal.to_owned()),
                };
                self.put_acceptance_question(task, Some(question)).await?;
            }
            self.watch.acceptance_question_deferred.insert(team.clone());
            return Ok(());
        }
        let now = Timestamp::now(&self.parts.clock)?;
        let number =
            next_number(&self.member_mut(task)?.1).ok_or_else(|| OwnerError::QuestionNumbers { task: task.clone() })?;
        let checks = self.acceptance_checks_text(failed).await;
        let checks = if let Some(refusal) = refusal {
            format!("{checks}\n\nThe follow-up team that the failed check asked for was not started: {refusal}")
        } else {
            checks
        };
        let values = Variables::new()
            .with("task", task.as_str())?
            .with("team", team.as_str())?
            .with("commit", commit.as_str())?
            .with("checks", checks)?;
        let text = self
            .parts
            .team_texts
            .render(TeamPrompt::NoticeAcceptanceQuestion, &values)?;
        self.write_question_rendered(task, &text, number, now).await?;
        let question = AcceptanceQuestion {
            number,
            team: team.clone(),
            commit: commit.clone(),
            checks: failed.iter().map(|record| record.check.clone()).collect(),
            state: AcceptanceQuestionState::Waiting,
            applied: false,
            refusal: None,
        };
        self.put_acceptance_question(task, Some(question)).await?;
        let located = self.locate(task)?;
        let mut events = Vec::new();
        let (status, notice) = match self
            .ask(task, &located, now, &mut events, QuestionOrigin::Harness)
            .await?
        {
            Asked::Recorded(_) => (TaskStatus::Questions, None),
            Asked::Unusable { notice, .. } => {
                self.put_acceptance_question(task, None).await?;
                (TaskStatus::Failed, Some(notice))
            }
        };
        match self.member_mut(task)?.1.status() {
            TaskStatus::Running | TaskStatus::Waiting => self.move_to(task, team, status, &mut events)?,
            TaskStatus::Queued => {
                self.move_to(task, team, TaskStatus::Running, &mut events)?;
                self.move_to(task, team, status, &mut events)?;
            }
            TaskStatus::Stopped
            | TaskStatus::Questions
            | TaskStatus::Paused
            | TaskStatus::Failed
            | TaskStatus::Done => {}
        }
        self.watch.acceptance_question_deferred.remove(team);
        self.commit(task, &located, now, events, notice).await
    }

    /// Retries the acceptance question of a failed `ask_human` acceptance that was not created yet: asks it when the
    /// lead is at rest, or keeps it deferred while the lead runs. Returns whether the question was asked or is still
    /// deferred.
    pub(in crate::daemon::owner) async fn retry_acceptance_question(
        &mut self,
        team: &agent_core::ids::TeamId,
    ) -> Result<bool, OwnerError> {
        let lead = self.lead_of(team)?;
        let pending = self.watch.acceptance_questions.get(&lead.task).and_then(|question| {
            (question.team == *team && question.is_deferred_refusal()).then(|| {
                question
                    .refusal
                    .clone()
                    .unwrap_or_else(|| "the follow-up team did not start".to_owned())
            })
        });
        let Some(Acceptance::Failed { commit, checks, .. }) =
            self.parts.state.team(team).and_then(Team::acceptance).cloned()
        else {
            if pending.is_some() {
                self.put_acceptance_question(&lead.task, None).await?;
            }
            self.watch.acceptance_question_deferred.remove(team);
            return Ok(false);
        };
        // A question still waiting or an answer not yet applied belongs to this failure; an applied answer of an
        // earlier failure, or a deferred refusal waiting to be asked, must not keep a new failed acceptance from
        // asking again.
        let current = self.watch.acceptance_questions.get(&lead.task).is_some_and(|question| {
            question.is_asked()
                || (matches!(
                    question.state,
                    AcceptanceQuestionState::RunAgain
                        | AcceptanceQuestionState::Accept
                        | AcceptanceQuestionState::FollowUp
                ) && !question.applied)
        });
        if current {
            self.watch.acceptance_question_deferred.remove(team);
            return Ok(false);
        }
        let may_follow_up = self
            .parts
            .state
            .team(team)
            .is_some_and(|found| found.follow_up_of().is_none());
        let asks_human = pending.is_some()
            || self.closing_checks(team, &lead.repo).iter().any(|check| {
                checks.contains(check.name())
                    && (check.on_fail() == OnFail::AskHuman
                        || (!may_follow_up && check.on_fail() == OnFail::FollowUpTask))
            });
        if !asks_human {
            self.watch.acceptance_question_deferred.remove(team);
            return Ok(false);
        }
        if self.lead_is_busy(&lead.task) {
            self.watch.acceptance_question_deferred.insert(team.clone());
            return Ok(true);
        }
        let records = match self.parts.store.load_stage_records(&lead.task).await {
            Ok(records) => records,
            Err(error) => {
                tracing::warn!(event = LogEvent::HistoryRecordIncomplete.as_str(), team = %team, task = %lead.task, error = %error_chain(&error), "the stage records of the failed acceptance cannot be read; its question is not asked yet");
                self.watch.acceptance_question_deferred.insert(team.clone());
                return Ok(true);
            }
        };
        let failed: Vec<StageCheckRecord> = records
            .into_iter()
            .filter(|record| {
                record.stage == StageName::BeforeTaskCloses
                    && record.commit == commit
                    && record.outcome != StageCheckOutcome::Passed
                    && checks.contains(&record.check)
            })
            .collect();
        if failed.is_empty() {
            if pending.is_some() {
                self.put_acceptance_question(&lead.task, None).await?;
            }
            self.watch.acceptance_question_deferred.remove(team);
            return Ok(false);
        }
        self.ask_acceptance_question(team, &lead, &commit, &failed, pending.as_deref())
            .await?;
        Ok(true)
    }

    /// The failed checks with their outcome and the last lines of their log, as the question shows them.
    async fn acceptance_checks_text(&self, failed: &[StageCheckRecord]) -> String {
        let mut sections = Vec::new();
        for record in failed {
            let tail = match read_log_tail(record.log.as_path()).await {
                Ok(tail) => tail,
                Err(error) => format!("(the log cannot be read: {error})"),
            };
            sections.push(format!(
                "- {} ({}) on {}:\n\n{}",
                record.check.as_str(),
                record.outcome.as_str(),
                record.commit.as_str(),
                quote(&tail)
            ));
        }
        sections.join("\n\n")
    }

    /// Replaces the acceptance question of `task` with `question`, or removes it when `question` is `None`, and writes
    /// the sidecar; the file is written before memory changes.
    ///
    /// # Errors
    /// [`OwnerError`] when the sidecar cannot be written or removed.
    pub(super) async fn put_acceptance_question(
        &mut self,
        task: &TaskId,
        question: Option<AcceptanceQuestion>,
    ) -> Result<(), OwnerError> {
        match &question {
            Some(question) => self.parts.store.save_acceptance_question(task, question).await?,
            None => self.parts.store.remove_acceptance_question(task).await?,
        }
        match question {
            Some(question) => {
                self.watch.acceptance_questions.insert(task.clone(), question);
            }
            None => {
                self.watch.acceptance_questions.remove(task);
            }
        }
        Ok(())
    }

    /// Records the human's answer `file` to the acceptance question `number` of `task`, then applies it. An answer
    /// given before is left as it is.
    ///
    /// # Errors
    /// [`OwnerError`] when the sidecar, the state or a stage cannot be written or started.
    pub(in crate::daemon::owner) async fn settle_acceptance_answer(
        &mut self,
        task: &TaskId,
        number: NonZeroU32,
        file: &QuestionsFile,
    ) -> Result<(), OwnerError> {
        let Some(question) = self.watch.acceptance_questions.get(task).cloned() else {
            return Ok(());
        };
        if question.number != number || !question.is_asked() {
            return Ok(());
        }
        let answer = match file.entries().first().and_then(Entry::verdict) {
            Some(Verdict::Own(own)) => acceptance_answer(own.as_str()),
            Some(Verdict::Accept) | None => None,
        };
        let state = match answer {
            Some(AcceptanceAnswer::RunAgain) => AcceptanceQuestionState::RunAgain,
            Some(AcceptanceAnswer::Accept) => AcceptanceQuestionState::Accept,
            Some(AcceptanceAnswer::Comment(text)) => {
                let answered = AcceptanceQuestion {
                    state: AcceptanceQuestionState::FollowUp,
                    refusal: Some(text),
                    ..question
                };
                self.put_acceptance_question(task, Some(answered.clone())).await?;
                return self.apply_acceptance_answer(task, answered).await;
            }
            None => return Ok(()),
        };
        let answered = AcceptanceQuestion { state, ..question };
        self.put_acceptance_question(task, Some(answered.clone())).await?;
        self.apply_acceptance_answer(task, answered).await
    }

    /// Applies the answer of `question` once: `a` reruns the failed checks on origin's base tip now, `b` accepts the
    /// team as the human does with `agent accept`.
    pub(in crate::daemon::owner) async fn apply_acceptance_answer(
        &mut self,
        task: &TaskId,
        question: AcceptanceQuestion,
    ) -> Result<(), OwnerError> {
        if question.applied {
            return Ok(());
        }
        match question.state {
            AcceptanceQuestionState::Deferred | AcceptanceQuestionState::Waiting => Ok(()),
            AcceptanceQuestionState::FollowUp => {
                let lead = self.lead_of(&question.team)?;
                let Some(text) = question.refusal.clone() else {
                    tracing::warn!(event = LogEvent::HistoryRecordIncomplete.as_str(), team = %question.team, task = %task, "the text of the acceptance answer c is missing; asking the human");
                    let refusal = "the text of the answer after c was not kept";
                    return self
                        .ask_acceptance_question(&question.team, &lead, &question.commit, &[], Some(refusal))
                        .await;
                };
                let failed_now = matches!(
                    self.parts.state.team(&question.team).and_then(Team::acceptance),
                    Some(Acceptance::Failed { commit, checks, .. })
                        if commit == &question.commit && question.checks.iter().all(|check| checks.contains(check))
                );
                if !failed_now {
                    let applied = AcceptanceQuestion {
                        applied: true,
                        ..question
                    };
                    return self.put_acceptance_question(task, Some(applied)).await;
                }
                if let Some(follow) = self.matching_follow_up_of(&question.team, &question.commit, &question.checks) {
                    self.accept_by_follow_up::<FollowUpList>(&question.team, &follow, None)
                        .await?;
                    return Ok(());
                }
                let records = match self.parts.store.load_stage_records(&lead.task).await {
                    Ok(records) => records,
                    Err(error) => {
                        tracing::warn!(event = LogEvent::HistoryRecordIncomplete.as_str(), team = %question.team, task = %task, error = %error_chain(&error), "the failed check records cannot be loaded; asking the human");
                        let refusal = format!("the failed check records cannot be read: {}", error_chain(&error));
                        return self
                            .ask_acceptance_question(&question.team, &lead, &question.commit, &[], Some(&refusal))
                            .await;
                    }
                };
                let failed: Vec<StageCheckRecord> = records
                    .into_iter()
                    .filter(|r| failed_closes(r, &question.commit, &question.checks))
                    .collect();
                if failed.is_empty() {
                    tracing::warn!(event = LogEvent::HistoryRecordIncomplete.as_str(), team = %question.team, task = %task, "the failed check records cannot be found; asking the human");
                    let refusal = "the failed check records cannot be found";
                    return self
                        .ask_acceptance_question(&question.team, &lead, &question.commit, &[], Some(refusal))
                        .await;
                }
                self.start_follow_up(&question.team, &lead, &failed, &failed[0], &FollowUpList::Answer(text))
                    .await
            }
            AcceptanceQuestionState::RunAgain => {
                let lead = self.lead_of(&question.team)?;
                let Some(commit) = self.acceptance_base_tip(&lead).await else {
                    tracing::warn!(event = LogEvent::GitCallFailed.as_str(), team = %question.team, task = %lead.task, "the base tip cannot be read for the acceptance rerun; the acceptance waits for the next look");
                    self.record_acceptance(&question.team, Acceptance::Pending);
                    self.save().await?;
                    self.look_at(&question.team);
                    let applied = AcceptanceQuestion {
                        applied: true,
                        ..question
                    };
                    return self.put_acceptance_question(task, Some(applied)).await;
                };
                let now = Timestamp::now(&self.parts.clock)?;
                self.record_acceptance(
                    &question.team,
                    Acceptance::Checking {
                        commit: commit.clone(),
                        since: now,
                    },
                );
                self.save().await?;
                let queued = self.start_acceptance_stage(&question.team, &lead, &commit).await?;
                if !queued {
                    return Ok(());
                }
                let applied = AcceptanceQuestion {
                    applied: true,
                    ..question
                };
                self.put_acceptance_question(task, Some(applied)).await
            }
            AcceptanceQuestionState::Accept => {
                if let Err(failure) = self
                    .accept_reply(AcceptRequest {
                        team: question.team.clone(),
                    })
                    .await?
                {
                    tracing::warn!(
                        event = LogEvent::RequestRefused.as_str(),
                        team = %question.team,
                        task = %task,
                        reason = %failure.message,
                        "the human's acceptance answer could not accept the team"
                    );
                }
                let applied = AcceptanceQuestion {
                    applied: true,
                    ..question
                };
                self.put_acceptance_question(task, Some(applied)).await
            }
        }
    }

    /// Closes the open acceptance question of `team` when the human accepts it with `agent accept`: the question stays
    /// unanswered, its lead returns to waiting so the closure can end it, and the sidecar is removed.
    ///
    /// # Errors
    /// [`OwnerError`] when the lead cannot be found or moved or the sidecar cannot be removed.
    pub(in crate::daemon::owner) async fn close_acceptance_question_for_accept(
        &mut self,
        team: &agent_core::ids::TeamId,
        look: &mut Look,
    ) -> Result<(), OwnerError> {
        let lead = self.lead_of(team)?;
        let Some(question) = self.watch.acceptance_questions.get(&lead.task).cloned() else {
            return Ok(());
        };
        if question.team != *team {
            return Ok(());
        }
        if question.is_deferred_refusal() {
            self.watch.acceptance_question_deferred.remove(team);
            return self.put_acceptance_question(&lead.task, None).await;
        }
        if !question.is_asked() {
            return Ok(());
        }
        let open = self
            .parts
            .state
            .find_task(&lead.task)
            .and_then(|found| found.member.open_question())
            .map(agent_core::state::Question::number);
        if open == Some(question.number) {
            if self.member_mut(&lead.task)?.1.status() == TaskStatus::Questions {
                self.move_to(&lead.task, team, TaskStatus::Queued, &mut look.events)?;
                self.move_to(&lead.task, team, TaskStatus::Running, &mut look.events)?;
                self.move_to(&lead.task, team, TaskStatus::Waiting, &mut look.events)?;
            }
            look.changed = true;
        }
        self.put_acceptance_question(&lead.task, None).await
    }

    /// Loads the acceptance questions of every task after a restart, drops one whose question the task never recorded,
    /// and applies an answer not yet applied.
    ///
    /// # Errors
    /// [`OwnerError`] when a sidecar cannot be read or written, a task is gone or an answer cannot be applied.
    pub(in crate::daemon::owner) async fn recover_acceptance_questions(&mut self) -> Result<(), OwnerError> {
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
            let question = self.parts.store.load_acceptance_question(&task).await?;
            let Some(question) = question else {
                continue;
            };
            if question.is_deferred_refusal() {
                if question.state == AcceptanceQuestionState::Deferred && question.number == NonZeroU32::MIN {
                    self.watch.acceptance_questions.insert(task.clone(), question);
                } else {
                    let normalized = AcceptanceQuestion {
                        number: NonZeroU32::MIN,
                        state: AcceptanceQuestionState::Deferred,
                        ..question
                    };
                    self.put_acceptance_question(&task, Some(normalized)).await?;
                }
                continue;
            }
            self.watch.acceptance_questions.insert(task.clone(), question.clone());
            if question.state == AcceptanceQuestionState::Waiting {
                self.reconcile_waiting_acceptance_question(&task, question).await?;
            } else if !question.applied {
                self.apply_acceptance_answer(&task, question).await?;
            }
        }
        let teams: Vec<agent_core::ids::TeamId> = self
            .parts
            .state
            .teams()
            .iter()
            .map(|team| team.id().clone())
            .filter(|team| !self.closed.contains(team))
            .collect();
        for team in teams {
            self.retry_acceptance_question(&team).await?;
        }
        Ok(())
    }

    /// Reconciles an acceptance question still marked waiting with the lead's own record of it and its file.
    async fn reconcile_waiting_acceptance_question(
        &mut self,
        task: &TaskId,
        question: AcceptanceQuestion,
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
            None => self.put_acceptance_question(task, None).await,
            Some(open) => {
                let path = self.parts.store.home().questions_file(task, question.number);
                match questions::read(&path).await {
                    Ok(loaded) if matches!(questions::judge(&loaded.file), Judgement::Answered) => {
                        self.settle_acceptance_answer(task, question.number, &loaded.file).await
                    }
                    Ok(_) if open => Ok(()),
                    Ok(_) => {
                        tracing::warn!(event = LogEvent::QuestionsFileInvalid.as_str(), task = %task, number = question.number.get(), "the answered question has no answer in its file; the acceptance question keeps waiting");
                        Ok(())
                    }
                    Err(problem) => {
                        tracing::warn!(event = LogEvent::QuestionsFileInvalid.as_str(), task = %task, number = question.number.get(), error = %error_chain(&problem), "the file of the acceptance question cannot be read; the acceptance question keeps waiting");
                        Ok(())
                    }
                }
            }
        }
    }
}
