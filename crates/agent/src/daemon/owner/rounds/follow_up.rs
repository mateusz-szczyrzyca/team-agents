//! The follow-up team of a failed `follow_up_task` check: the check's file with the output quoted, and the source agents.

use std::path::PathBuf;

use agent_core::config::{CheckName, OnFail, RepoName, RulesFileName, StageName};
use agent_core::ids::{AgentName, TeamId};
use agent_core::kinds::Role;
use agent_core::log::LogEvent;
use agent_core::prompt::{TeamPrompt, Variables};
use agent_core::protocol::{AgentList, AgentListError, Failure, Reply, RunRequest};
use agent_core::state::{
    Acceptance, AcceptanceBy, CommitId, StageCheckOutcome, StageCheckRecord, TaskListText, Team, Timestamp,
};
use agent_core::task_list::{TaskListError, WorkerStepsError, suspect_item_lines};
use agent_runtime::process::error_chain;
use tokio::sync::oneshot;

use super::super::stage_output::read_log_tail;
use super::super::teams::{FollowUpOf, Look};
use super::{AutopilotNotice, Lead, Owner, OwnerError, layout_notification};

/// The answer of a follow-up start: source team, failed checks, check, file and reply or lost channel.
#[derive(Debug)]
pub(in crate::daemon::owner) struct FollowUpAnswer {
    source: TeamId,
    failed: Vec<StageCheckRecord>,
    record: StageCheckRecord,
    file: RulesFileName,
    answer: Result<Result<Reply, Failure>, oneshot::error::RecvError>,
}

/// Why a follow-up start was refused, as the question for the human shows it.
#[derive(Debug, thiserror::Error)]
pub(super) enum FollowUpRefusal {
    #[error("team {0} is gone")]
    TeamGone(TeamId),
    #[error("repository {0} has no checkout")]
    NoCheckout(RepoName),
    #[error("cannot read {0}: {1}")]
    Unreadable(PathBuf, String),
    #[error("cannot read check {0}: {1}")]
    LogUnreadable(CheckName, String),
    #[error("follow-up file {0}: {1}")]
    InvalidTaskList(RulesFileName, #[source] TaskListError),
    #[error(
        "follow-up file {0} has lines that look like items but are not items:\n{1}\nAn item is `[ ] N.M Title` at column 0 under a feature `N. Title`. Write it so, or indent the line to keep it as text."
    )]
    SuspectItems(RulesFileName, String),
    #[error("follow-up file {0}: {1}")]
    InvalidWorkerSteps(RulesFileName, #[source] WorkerStepsError),
    #[error("agents of team {0}: {1}")]
    InvalidAgents(TeamId, #[source] AgentListError),
}

/// Whether `record` is a failed or timed-out `before_task_closes` record of `commit` for one of `checks`.
fn failed_closes(record: &StageCheckRecord, commit: &CommitId, checks: &[CheckName]) -> bool {
    record.stage == StageName::BeforeTaskCloses
        && record.commit == *commit
        && record.outcome != StageCheckOutcome::Passed
        && checks.contains(&record.check)
}

impl Owner {
    /// The follow-up team that `source` started, if the state holds one.
    fn follow_up_team_of(&self, source: &TeamId) -> Option<TeamId> {
        let is_follow = |team: &Team| (team.follow_up_of() == Some(source)).then(|| team.id().clone());
        self.parts.state.teams().iter().find_map(is_follow)
    }

    /// Accepts every source team whose follow-up the state holds and restarts a lost follow-up start.
    ///
    /// # Errors
    /// [`OwnerError`] when the acceptance or a recovered follow-up cannot be recorded.
    pub(in crate::daemon::owner) async fn recover_follow_ups(&mut self) -> Result<(), OwnerError> {
        let mut sources = Vec::new();
        for team in self.parts.state.teams() {
            if matches!(team.acceptance(), Some(Acceptance::Failed { .. })) {
                sources.push((team.id().clone(), team.follow_up_of().is_some()));
            }
        }
        for (source, is_follow_up) in sources {
            if let Some(follow) = self.follow_up_team_of(&source) {
                let notice = self.recovered_follow_up_notice(&source).await;
                self.accept_by_follow_up(&source, &follow, notice.as_ref().map(|(r, f)| (r, f)))
                    .await?;
            } else if !is_follow_up && !self.watch.follow_up_pending.contains(&source) {
                self.recover_lost_follow_up(&source).await?;
            }
        }
        Ok(())
    }

    /// The failed follow-up check record and file of `source` for its started notice after a restart.
    async fn recovered_follow_up_notice(&self, source: &TeamId) -> Option<(StageCheckRecord, RulesFileName)> {
        let found = self.parts.state.team(source)?;
        let Acceptance::Failed { commit, checks, .. } = found.acceptance()? else {
            return None;
        };
        let listed = self.closing_checks(source, found.repo());
        let check = listed
            .iter()
            .find(|c| c.on_fail() == OnFail::FollowUpTask && checks.contains(c.name()))?;
        let file = check.follow_up()?.clone();
        let lead = self.lead_of(source).ok()?;
        let records = match self.parts.store.load_stage_records(&lead.task).await {
            Ok(records) => records,
            Err(error) => {
                tracing::warn!(event = LogEvent::HistoryRecordIncomplete.as_str(), team = %source, task = %lead.task, error = %error_chain(&error), "the stage records of a recovered follow-up source cannot be read; its started notice has no check record");
                return None;
            }
        };
        let mut records = records.into_iter();
        let record = records.find(|r| failed_closes(r, commit, checks) && r.check == *check.name())?;
        Some((record, file))
    }

    /// Starts the follow-up of `source` again from its failed records, unless a sidecar or `ask_human` check handles it.
    async fn recover_lost_follow_up(&mut self, source: &TeamId) -> Result<(), OwnerError> {
        let Some(found) = self.parts.state.team(source) else {
            return Ok(());
        };
        let Some(Acceptance::Failed { commit, checks, .. }) = found.acceptance().cloned() else {
            return Ok(());
        };
        let listed = self.closing_checks(source, found.repo());
        let mut failed_checks = listed.iter().filter(|c| checks.contains(c.name()));
        if failed_checks.clone().any(|c| c.on_fail() == OnFail::AskHuman)
            || !failed_checks.any(|c| c.on_fail() == OnFail::FollowUpTask && c.follow_up().is_some())
        {
            return Ok(());
        }
        let Ok(lead) = self.lead_of(source) else {
            tracing::warn!(event = LogEvent::HistoryRecordIncomplete.as_str(), team = %source, "the lead of a failed follow-up source cannot be found; its follow-up is not recovered");
            return Ok(());
        };
        match self.parts.store.load_acceptance_question(&lead.task).await {
            Ok(Some(q)) if q.team == *source && q.commit == commit && !q.applied => return Ok(()),
            Ok(_) => {}
            Err(error) => {
                tracing::warn!(event = LogEvent::HistoryRecordIncomplete.as_str(), team = %source, task = %lead.task, error = %error_chain(&error), "the acceptance question of a failed follow-up source cannot be read; its follow-up is not recovered");
                return Ok(());
            }
        }
        let records = match self.parts.store.load_stage_records(&lead.task).await {
            Ok(records) => records,
            Err(error) => {
                tracing::warn!(event = LogEvent::HistoryRecordIncomplete.as_str(), team = %source, task = %lead.task, error = %error_chain(&error), "the stage records of a failed follow-up source cannot be read; asking the human");
                let refusal = format!("the failed check records cannot be read: {}", error_chain(&error));
                return self
                    .ask_acceptance_question(source, &lead, &commit, &[], Some(&refusal))
                    .await;
            }
        };
        let failed: Vec<StageCheckRecord> = records
            .into_iter()
            .filter(|r| failed_closes(r, &commit, &checks))
            .collect();
        if failed.is_empty() {
            tracing::warn!(event = LogEvent::HistoryRecordIncomplete.as_str(), team = %source, task = %lead.task, "the failed stage records of a follow-up source cannot be found; asking the human");
            let refusal = "the failed check records cannot be found";
            return self
                .ask_acceptance_question(source, &lead, &commit, &[], Some(refusal))
                .await;
        }
        if let Some((record, file)) = failed.iter().find_map(|r| {
            listed
                .iter()
                .find(|c| c.name() == &r.check && c.on_fail() == OnFail::FollowUpTask)
                .and_then(|c| c.follow_up().map(|f| (r.clone(), f.clone())))
        }) {
            self.start_follow_up(source, &lead, &failed, &record, &file).await?;
        }
        Ok(())
    }

    /// Starts the follow-up of `source` from `record`, accepts it by an existing one, or ignores a pending one.
    ///
    /// # Errors
    /// [`OwnerError`] when the start cannot be handed to the owner or the question cannot be asked.
    pub(super) async fn start_follow_up(
        &mut self,
        source: &TeamId,
        lead: &Lead,
        failed: &[StageCheckRecord],
        record: &StageCheckRecord,
        file: &RulesFileName,
    ) -> Result<(), OwnerError> {
        if let Some(existing) = self.follow_up_team_of(source) {
            return self.accept_by_follow_up(source, &existing, Some((record, file))).await;
        }
        if !self.watch.follow_up_pending.insert(source.clone()) {
            return Ok(());
        }
        let request = match self.follow_up_request(source, record, file).await {
            Ok(request) => request,
            Err(refusal) => {
                self.watch.follow_up_pending.remove(source);
                return self
                    .ask_acceptance_question(source, lead, &record.commit, failed, Some(&refusal.to_string()))
                    .await;
            }
        };
        let (reply, answer) = oneshot::channel();
        let follow_up_of = FollowUpOf {
            source: source.clone(),
            commit: record.commit.clone(),
        };
        if let Err(error) = self.run_request_of(request, reply, Some(follow_up_of)).await {
            self.watch.follow_up_pending.remove(source);
            return Err(error);
        }
        let (source, failed, record, file) = (source.clone(), failed.to_vec(), record.clone(), file.clone());
        self.watch.follow_up_answers.spawn(async move {
            let answer = answer.await;
            FollowUpAnswer {
                source,
                failed,
                record,
                file,
                answer,
            }
        });
        Ok(())
    }

    /// Accepts the source team when the follow-up started, or asks the human with the refusal.
    ///
    /// # Errors
    /// [`OwnerError`] when the acceptance cannot be recorded or the question cannot be asked.
    pub(in crate::daemon::owner) async fn follow_up_answer_done(
        &mut self,
        joined: Result<(tokio::task::Id, FollowUpAnswer), tokio::task::JoinError>,
    ) -> Result<(), OwnerError> {
        let (_, found) = joined.map_err(OwnerError::StageAnswer)?;
        let (source, failed) = (found.source, found.failed);
        let (record, file, answer) = (found.record, found.file, found.answer);
        self.watch.follow_up_pending.remove(&source);
        if !self.parts.state.team(&source).is_some_and(
            |team| matches!(team.acceptance(), Some(Acceptance::Failed { commit, .. }) if commit == &record.commit),
        ) {
            return Ok(());
        }
        let refusal = match answer {
            Ok(Ok(Reply::Started { team, .. })) => {
                let accept = self.accept_by_follow_up(&source, &team, Some((&record, &file)));
                return accept.await;
            }
            Ok(Ok(other)) => format!("the follow-up team was not started: the daemon replied {other:?}"),
            Ok(Err(failure)) => failure.message,
            Err(error) => {
                let detail = error_chain(&error);
                tracing::warn!(event = LogEvent::TeamNotStarted.as_str(), team = %source, error = %detail, "the answer of a follow-up start was lost");
                format!("the answer of the follow-up start was lost: {detail}")
            }
        };
        let lead = self.lead_of(&source)?;
        let question = self.ask_acceptance_question(&source, &lead, &record.commit, &failed, Some(&refusal));
        question.await
    }

    /// Accepts `source` by `follow`, notices the start first when given, then closes it as the checks would have.
    async fn accept_by_follow_up(
        &mut self,
        source: &TeamId,
        follow: &TeamId,
        notice: Option<(&StageCheckRecord, &RulesFileName)>,
    ) -> Result<(), OwnerError> {
        let state = &self.parts.state;
        let failed = state
            .team(source)
            .is_some_and(|t| matches!(t.acceptance(), Some(Acceptance::Failed { .. })));
        if !failed {
            return Ok(());
        }
        let now = Timestamp::now(&self.parts.clock)?;
        if let Some((record, file)) = notice {
            self.tell_follow_up_started(source, follow, record, file, now)?;
        }
        let by = AcceptanceBy::FollowUp(follow.clone());
        self.record_acceptance(source, Acceptance::Accepted { at: now, by });
        let mut look = Look {
            changed: true,
            ..Look::default()
        };
        self.close_if_finished(source, &mut look).await?;
        self.finish_look(source, look).await?;
        if self.closed.contains(source) {
            self.cleanup_merged_worktrees(source).await;
        }
        Ok(())
    }

    /// Tells the human that `follow` started to follow up the failed check `record` of `source`.
    fn tell_follow_up_started(
        &self,
        source: &TeamId,
        follow: &TeamId,
        record: &StageCheckRecord,
        file: &RulesFileName,
        now: Timestamp,
    ) -> Result<(), OwnerError> {
        let lead = self.lead_of(source)?;
        let values = Variables::new()
            .with("team", follow.as_str())
            .and_then(|v| v.with("check", record.check.as_str()))
            .and_then(|v| v.with("source", source.as_str()))
            .and_then(|v| v.with("stage", StageName::BeforeTaskCloses.as_str()))
            .and_then(|v| v.with("outcome", record.outcome.as_str()))
            .and_then(|v| v.with("commit", record.commit.as_str()))
            .and_then(|v| v.with("repo", lead.repo.as_str()))
            .and_then(|v| v.with("file", file.as_str()));
        self.tell_human_notice(AutopilotNotice::FollowUpStarted, values, &lead, now, |v, c| {
            let text = self.parts.team_texts.render(TeamPrompt::NoticeFollowUpStarted, v)?;
            Ok(layout_notification(AutopilotNotice::FollowUpStarted.kind(), c, &text)?)
        });
        Ok(())
    }

    /// The start of a follow-up of `source` from `record` and `file`.
    ///
    /// # Errors
    /// A [`FollowUpRefusal`] when a part of the start cannot be made.
    pub(super) async fn follow_up_request(
        &self,
        source: &TeamId,
        record: &StageCheckRecord,
        file: &RulesFileName,
    ) -> Result<RunRequest, FollowUpRefusal> {
        let found = self.parts.state.team(source);
        let found = found.ok_or_else(|| FollowUpRefusal::TeamGone(source.clone()))?;
        let repo = found.repo().clone();
        let checkout = self.checkout_of_repo(&repo).await;
        let checkout = checkout.ok_or_else(|| FollowUpRefusal::NoCheckout(repo.clone()))?;
        let rules = self.parts.store.home().rules_dir();
        let path = rules.join(repo.as_str()).join(file.as_str());
        let text = tokio::fs::read_to_string(&path)
            .await
            .map_err(|e| FollowUpRefusal::Unreadable(path.clone(), error_chain(&e)))?;
        let output = read_log_tail(record.log.as_path())
            .await
            .map_err(|e| FollowUpRefusal::LogUnreadable(record.check.clone(), error_chain(&e)))?;
        let lines: Vec<&str> = output.lines().collect();
        let (check, outcome, commit) = (record.check.as_str(), record.outcome.as_str(), record.commit.as_str());
        let header = format!("Follow-up of team {source}: check {check} {outcome} on {commit}. Its output:");
        let list = agent_core::follow_up::task_list_with_output(&text, &header, &lines);
        let task_list = TaskListText::new(list).map_err(|e| FollowUpRefusal::InvalidTaskList(file.clone(), e))?;
        let suspect = suspect_item_lines(task_list.text());
        if !suspect.is_empty() {
            let rows: Vec<String> = suspect
                .iter()
                .map(|l| format!("  line {}: {}", l.line, l.text))
                .collect();
            return Err(FollowUpRefusal::SuspectItems(file.clone(), rows.join("\n")));
        }
        for item in task_list.list().items() {
            task_list
                .list()
                .worker_steps(item.id)
                .map_err(|e| FollowUpRefusal::InvalidWorkerSteps(file.clone(), e))?;
        }
        let mut names: Vec<AgentName> = Vec::new();
        for (role, member) in found.crew().roster() {
            if matches!(role, Role::Solo | Role::Coordinator | Role::Member | Role::Worker) {
                names.push(member.agent().agent_name());
            }
        }
        let agents = AgentList::try_from(names).map_err(|e| FollowUpRefusal::InvalidAgents(source.clone(), e))?;
        Ok(RunRequest {
            allow_unpushed_base: false,
            repo,
            checkout,
            agents,
            task_list,
            coordinator: found.crew().coordinator().map(|member| member.agent().agent_name()),
            merge: found.merge(),
        })
    }
}

#[cfg(test)]
mod tests;
