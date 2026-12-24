//! The follow-up team of a failed `after_pr_merged` check: automatic for `on_fail = "follow_up_task"`, or started by the
//! human's `c <text>` answer. The source team and its merged round are not changed; a refused start becomes a question.

use agent_core::config::{CheckName, OnFail, StageName};
use agent_core::ids::{TaskId, TeamId};
use agent_core::log::LogEvent;
use agent_core::prompt::{TeamPrompt, Variables, VariablesError};
use agent_core::protocol::Reply;
use agent_core::state::{
    AfterMergeQuestion, AfterMergeQuestionState, CommitId, FollowUpKey, PrNumber, StageCheckOutcome, StageCheckRecord,
    Timestamp,
};
use agent_runtime::process::error_chain;
use tokio::sync::oneshot;

use super::follow_up::{FollowUpCompletion, FollowUpList, MergedStart};
use super::{AutopilotNotice, Lead, Owner, OwnerError, layout_notification};

/// Adds the names of `checks` that `question` does not hold yet, so that the question covers them.
fn add_missing_checks(question: &mut AfterMergeQuestion, checks: &[CheckName]) {
    let missing: Vec<CheckName> = checks
        .iter()
        .filter(|check| !question.checks.contains(check))
        .cloned()
        .collect();
    question.checks.extend(missing);
}

impl Owner {
    /// Whether `team` is a follow-up team: its own failed checks are asked of the human, never followed up again.
    pub(super) fn is_follow_up_team(&self, team: &TeamId) -> bool {
        self.parts
            .state
            .team(team)
            .is_some_and(|found| found.follow_up_of().is_some())
    }

    /// Starts the follow-up of the failed `after_pr_merged` check `record` of merged pull request `pr`, published by
    /// `publisher`, with `list` as its task list. Nothing starts when its follow-up team exists or is being started.
    /// A start that cannot be made is kept as a question of the lead, with its refusal.
    ///
    /// # Errors
    /// [`OwnerError`] when the start cannot be handed to the owner or the question cannot be kept.
    pub(super) async fn start_after_merge_follow_up(
        &mut self,
        team: &TeamId,
        publisher: &TaskId,
        pr: PrNumber,
        record: &StageCheckRecord,
        list: FollowUpList,
    ) -> Result<(), OwnerError> {
        let key = FollowUpKey {
            source: team.clone(),
            stage: StageName::AfterPrMerged,
            check: record.check.clone(),
            commit: record.commit.clone(),
        };
        let pending = (team.clone(), record.check.clone(), record.commit.clone());
        if self.follow_up_started_for(team, &key) {
            // The follow-up was started before: a `c` answer still waiting for its start is settled as started.
            let Some(lead) = self.lead_or_log(team) else {
                return Ok(());
            };
            return self.keep_started_after_merge(&lead, team, pr, &record.commit).await;
        }
        if self.watch.after_merge_follow_ups_pending.contains_key(&pending) {
            return Ok(());
        }
        // Pending while the request is built: a second start of the same follow-up waits for this one.
        let merged = MergedStart {
            pr,
            publisher: publisher.clone(),
        };
        self.watch
            .after_merge_follow_ups_pending
            .insert(pending.clone(), merged);
        let request = match self.follow_up_request_for(team, record, list.clone(), Some(pr)).await {
            Ok(request) => request,
            Err(refusal) => {
                self.watch.after_merge_follow_ups_pending.remove(&pending);
                let checks = std::slice::from_ref(&record.check);
                return self
                    .refuse_after_merge_follow_up(team, publisher, pr, &record.commit, checks, &refusal.to_string())
                    .await;
            }
        };
        let (reply, answer) = oneshot::channel();
        if let Err(error) = self.run_request_of(request, reply, Some(key)).await {
            self.watch.after_merge_follow_ups_pending.remove(&pending);
            return Err(error);
        }
        let (source, record) = (team.clone(), record.clone());
        self.watch.follow_up_answers.spawn(async move {
            FollowUpCompletion {
                source,
                failed: Vec::new(),
                record,
                list,
                answer: answer.await,
            }
        });
        Ok(())
    }

    /// Settles the start of an after-merge follow-up when its answer arrives: a started team is noticed, a refused one
    /// becomes a question of the lead. The source team is looked at again afterwards: it was held open for this answer.
    ///
    /// # Errors
    /// [`OwnerError`] when the notice cannot be rendered or the question cannot be kept.
    pub(super) async fn after_merge_follow_up_done(&mut self, found: FollowUpCompletion) -> Result<(), OwnerError> {
        let source = found.source.clone();
        let result = self.settle_after_merge_follow_up(found).await;
        self.look_at(&source);
        result
    }

    /// The settle of [`Self::after_merge_follow_up_done`]: removes the pending start and tells its result.
    async fn settle_after_merge_follow_up(&mut self, found: FollowUpCompletion) -> Result<(), OwnerError> {
        let pending = (
            found.source.clone(),
            found.record.check.clone(),
            found.record.commit.clone(),
        );
        let Some(merged) = self.watch.after_merge_follow_ups_pending.remove(&pending) else {
            return Ok(());
        };
        let refusal = match found.answer {
            Ok(Ok(Reply::Started { team, .. })) => {
                let Some(lead) = self.lead_or_log(&found.source) else {
                    return Ok(());
                };
                self.keep_started_after_merge(&lead, &found.source, merged.pr, &found.record.commit)
                    .await?;
                self.tell_after_merge_follow_up_started(
                    &lead,
                    &found.source,
                    &team,
                    &found.record,
                    &found.list,
                    merged.pr,
                );
                return Ok(());
            }
            Ok(Ok(other)) => format!("the follow-up team was not started: the daemon replied {other:?}"),
            Ok(Err(failure)) => failure.message,
            Err(error) => format!("the answer of the follow-up start was lost: {}", error_chain(&error)),
        };
        let checks = std::slice::from_ref(&found.record.check);
        self.refuse_after_merge_follow_up(
            &found.source,
            &merged.publisher,
            merged.pr,
            &found.record.commit,
            checks,
            &refusal,
        )
        .await
    }

    /// Starts the follow-up that the human's `c <text>` answer of `question` asks for, from the failed check the answer
    /// concerns; a question without a failed record of its checks is refused.
    ///
    /// # Errors
    /// [`OwnerError`] when the records cannot be read or the start cannot be made.
    pub(super) async fn start_after_merge_answer(&mut self, question: &AfterMergeQuestion) -> Result<(), OwnerError> {
        let Some(text) = question.follow_up_text.clone() else {
            return self
                .refuse_after_merge_follow_up(
                    &question.team,
                    &question.publisher,
                    question.pr,
                    &question.commit,
                    &question.checks,
                    "the text of the answer is missing from the question file",
                )
                .await;
        };
        let records = self.parts.store.load_stage_records(&question.publisher).await?;
        let failed = records.into_iter().find(|record| {
            record.stage == StageName::AfterPrMerged
                && record.commit == question.commit
                && record.outcome != StageCheckOutcome::Passed
                && question.checks.contains(&record.check)
        });
        match failed {
            Some(record) => {
                self.start_after_merge_follow_up(
                    &question.team,
                    &question.publisher,
                    question.pr,
                    &record,
                    FollowUpList::Answer(text),
                )
                .await
            }
            None => {
                self.refuse_after_merge_follow_up(
                    &question.team,
                    &question.publisher,
                    question.pr,
                    &question.commit,
                    &question.checks,
                    "the failed check records of the answer cannot be found",
                )
                .await
            }
        }
    }

    /// Starts the automatic follow-ups of the failed `follow_up_task` checks among `records` of merged pull request
    /// `pr` at `commit`. A follow-up team starts none: its own failure is kept as a question.
    ///
    /// # Errors
    /// [`OwnerError`] when a start cannot be handed to the owner or a refusal cannot be kept.
    pub(super) async fn start_after_merge_follow_ups(
        &mut self,
        team: &TeamId,
        publisher: &TaskId,
        pr: PrNumber,
        commit: &CommitId,
        records: &[StageCheckRecord],
    ) -> Result<(), OwnerError> {
        if self.is_follow_up_team(team) {
            return Ok(());
        }
        let Some(lead) = self.lead_or_log(team) else {
            return Ok(());
        };
        let configured = self.stage_checks(team, &lead.repo, StageName::AfterPrMerged);
        // An unanswered, dismissed or answered question of the lead about this check decides it, not a restart.
        let asked = self
            .watch
            .after_merge_questions
            .get(&lead.task)
            .cloned()
            .unwrap_or_default();
        for record in records.iter().filter(|r| {
            r.stage == StageName::AfterPrMerged && r.commit == *commit && r.outcome != StageCheckOutcome::Passed
        }) {
            if asked
                .iter()
                .any(|q| q.pr == pr && q.commit == *commit && q.checks.contains(&record.check))
            {
                continue;
            }
            let file = configured
                .iter()
                .find(|check| check.name() == &record.check && check.on_fail() == OnFail::FollowUpTask)
                .and_then(|check| check.follow_up().cloned());
            if let Some(file) = file {
                self.start_after_merge_follow_up(team, publisher, pr, record, FollowUpList::File(file))
                    .await?;
            }
        }
        Ok(())
    }

    /// Keeps a refused follow-up start of `checks` at `commit` as a question of the lead: a deferred question carries
    /// the refusal, a question that replaces a `c` answer is asked again with it, and a pull request whose question is
    /// already asked or settled gets a notice instead.
    async fn refuse_after_merge_follow_up(
        &mut self,
        team: &TeamId,
        publisher: &TaskId,
        pr: PrNumber,
        commit: &CommitId,
        checks: &[CheckName],
        refusal: &str,
    ) -> Result<(), OwnerError> {
        let Some(lead) = self.lead_or_log(team) else {
            return Ok(());
        };
        let mut questions = self
            .watch
            .after_merge_questions
            .get(&lead.task)
            .cloned()
            .unwrap_or_default();
        let settled = questions
            .iter()
            .position(|q| q.pr == pr && q.commit == *commit)
            .and_then(|index| questions.get(index).map(|q| (index, q.state)));
        match settled {
            None => questions.push(AfterMergeQuestion {
                number: std::num::NonZeroU32::MIN,
                team: team.clone(),
                publisher: publisher.clone(),
                pr,
                commit: commit.clone(),
                checks: checks.to_vec(),
                state: AfterMergeQuestionState::Deferred,
                follow_up_text: None,
                refusal: Some(refusal.to_owned()),
            }),
            Some((index, AfterMergeQuestionState::Deferred | AfterMergeQuestionState::FollowUp)) => {
                if let Some(question) = questions.get_mut(index) {
                    question.state = AfterMergeQuestionState::Deferred;
                    question.follow_up_text = None;
                    question.refusal = Some(refusal.to_owned());
                    add_missing_checks(question, checks);
                }
            }
            Some((index, state)) => {
                // The refusal joins the asked or settled question, with its checks and text, so a restart keeps them.
                if let Some(question) = questions.get_mut(index) {
                    add_missing_checks(question, checks);
                    question.refusal = Some(refusal.to_owned());
                }
                let told = questions.get(index).cloned();
                self.put_after_merge_questions(&lead.task, questions).await?;
                if let Some(question) = told {
                    let now = Timestamp::now(&self.parts.clock)?;
                    let settled = state != AfterMergeQuestionState::Waiting;
                    self.tell_after_merge_refusal(&lead, &question, checks, settled, now);
                }
                return Ok(());
            }
        }
        self.put_after_merge_questions(&lead.task, questions).await?;
        self.ask_deferred_after_merge(&lead.task).await
    }

    /// Notices the human that the after-merge follow-up `follow` started for the failed check `record` of `pr`.
    fn tell_after_merge_follow_up_started(
        &self,
        lead: &Lead,
        source: &TeamId,
        follow: &TeamId,
        record: &StageCheckRecord,
        list: &FollowUpList,
        pr: PrNumber,
    ) {
        let now = match Timestamp::now(&self.parts.clock) {
            Ok(now) => now,
            Err(error) => {
                tracing::warn!(event = LogEvent::GateCannotStart.as_str(), team = %source, error = %error_chain(&error), "the started follow-up notice has no time");
                return;
            }
        };
        let list_text = match list {
            FollowUpList::File(file) => format!("rules/{}/{}", lead.repo.as_str(), file.as_str()),
            FollowUpList::Answer(_) => "the text written after c)".to_owned(),
        };
        let values = Variables::new()
            .with("team", follow.as_str())
            .and_then(|v| v.with("check", record.check.as_str()))
            .and_then(|v| v.with("source", source.as_str()))
            .and_then(|v| v.with("pr", pr.to_string()))
            .and_then(|v| v.with("commit", record.commit.as_str()))
            .and_then(|v| v.with("list", list_text.as_str()));
        self.tell_after_merge_notice(
            AutopilotNotice::AfterMergeFollowUpStarted,
            TeamPrompt::NoticeAfterMergeFollowUpStarted,
            values,
            lead,
            now,
        );
    }

    /// The lead of `team` for a notice or a question about its after-merge follow-up. A team that is gone (removed while
    /// its follow-up starts) has nobody to tell: that is logged, and the owner goes on, since an error would end the daemon.
    pub(super) fn lead_or_log(&self, team: &TeamId) -> Option<Lead> {
        match self.lead_of(team) {
            Ok(lead) => Some(lead),
            Err(error) => {
                tracing::warn!(event = LogEvent::GateCannotStart.as_str(), team = %team, error = %error_chain(&error), "an after-merge follow-up has no lead to tell");
                None
            }
        }
    }

    /// Whether the follow-up `key` was started: its team exists, or the source team keeps its key after the team was
    /// removed. The source keeps the key in the save that creates the team, so no restart starts it again.
    fn follow_up_started_for(&self, source: &TeamId, key: &FollowUpKey) -> bool {
        self.parts.state.teams().iter().any(|t| t.follow_up_key() == Some(key))
            || self
                .parts
                .state
                .team(source)
                .is_some_and(|found| found.follow_up_started().contains(key))
    }

    /// Moves the `c` answer of the started follow-up of the failed check `check` of `pr` at `commit` from `follow_up` to
    /// `started`, so that its text is not kept and a restart does not start it. Nothing else of the sidecar changes.
    ///
    /// # Errors
    /// [`OwnerError`] when the sidecar cannot be written.
    async fn keep_started_after_merge(
        &mut self,
        lead: &Lead,
        source: &TeamId,
        pr: PrNumber,
        commit: &CommitId,
    ) -> Result<(), OwnerError> {
        let mut questions = self
            .watch
            .after_merge_questions
            .get(&lead.task)
            .cloned()
            .unwrap_or_default();
        let answered = questions.iter().position(|q| {
            q.team == *source && q.pr == pr && q.commit == *commit && q.state == AfterMergeQuestionState::FollowUp
        });
        if let Some(question) = answered.and_then(|index| questions.get_mut(index)) {
            question.state = AfterMergeQuestionState::Started;
            question.follow_up_text = None;
            self.put_after_merge_questions(&lead.task, questions).await?;
        }
        Ok(())
    }

    /// Tells the human the refusal kept on `question` for `checks`. An asked question keeps it for its answer, so the
    /// notice says it is told again with the answer; a settled question is not asked again, and the notice says so.
    pub(super) fn tell_after_merge_refusal(
        &self,
        lead: &Lead,
        question: &AfterMergeQuestion,
        checks: &[CheckName],
        settled: bool,
        now: Timestamp,
    ) {
        let Some(refusal) = question.refusal.as_deref() else {
            return;
        };
        let check = checks.first().map_or("-", CheckName::as_str);
        let values = Variables::new()
            .with("team", question.team.as_str())
            .and_then(|v| v.with("check", check))
            .and_then(|v| v.with("pr", question.pr.to_string()))
            .and_then(|v| v.with("commit", question.commit.as_str()))
            .and_then(|v| v.with("refusal", refusal));
        let (notice, prompt) = if settled {
            (
                AutopilotNotice::AfterMergeFollowUpRefusedSettled,
                TeamPrompt::NoticeAfterMergeFollowUpRefusedSettled,
            )
        } else {
            (
                AutopilotNotice::AfterMergeFollowUpRefused,
                TeamPrompt::NoticeAfterMergeFollowUpRefused,
            )
        };
        self.tell_after_merge_notice(notice, prompt, values, lead, now);
    }

    /// Notices the human `notice`, its text rendered from the team prompt `prompt` with `values`.
    fn tell_after_merge_notice(
        &self,
        notice: AutopilotNotice,
        prompt: TeamPrompt,
        values: Result<Variables, VariablesError>,
        lead: &Lead,
        now: Timestamp,
    ) {
        self.tell_human_notice(notice, values, lead, now, |v, c| {
            let text = self.parts.team_texts.render(prompt, v)?;
            Ok(layout_notification(notice.kind(), c, &text)?)
        });
    }
}
