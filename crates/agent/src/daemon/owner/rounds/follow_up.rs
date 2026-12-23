//! The follow-up team of a failed `follow_up_task` check: the check's file with the output quoted, and the source agents.

use std::path::PathBuf;

use agent_core::config::{CheckName, OnFail, RepoName, RulesFileName, StageName};
use agent_core::ids::{AgentName, TeamId};
use agent_core::kinds::Role;
use agent_core::log::LogEvent;
use agent_core::prompt::{TeamPrompt, Variables};
use agent_core::protocol::{AgentList, AgentListError, Failure, Reply, RunRequest};
use agent_core::state::{
    Acceptance, AcceptanceBy, AcceptanceQuestionState, CommitId, FollowUpKey, StageCheckOutcome, StageCheckRecord,
    TaskListText, Team, Timestamp,
};
use agent_core::task_list::{TaskListError, WorkerStepsError, suspect_item_lines};
use agent_runtime::process::error_chain;
use tokio::sync::oneshot;

use super::super::stage_output::read_log_tail;
use super::super::teams::Look;
use super::{AutopilotNotice, Lead, Owner, OwnerError, layout_notification};

/// The answer of a follow-up start from a rules file: source team, failed checks, check, file and reply or lost channel.
#[derive(Debug)]
pub(in crate::daemon::owner) struct FollowUpAnswer {
    source: TeamId,
    failed: Vec<StageCheckRecord>,
    record: StageCheckRecord,
    file: RulesFileName,
    answer: Result<Result<Reply, Failure>, oneshot::error::RecvError>,
}

/// The answer of a follow-up start: source team, failed checks, check, task-list source and reply or lost channel.
#[derive(Debug)]
pub(in crate::daemon::owner) struct FollowUpCompletion {
    source: TeamId,
    failed: Vec<StageCheckRecord>,
    record: StageCheckRecord,
    list: FollowUpList,
    answer: Result<Result<Reply, Failure>, oneshot::error::RecvError>,
}

/// Where the task list of a follow-up team comes from: the file that a check names, or the text that the human wrote
/// after `c` in a question.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::daemon::owner) enum FollowUpList {
    /// The file `follow_up` of the rules directory of the repository.
    File(RulesFileName),
    /// The human's text, which is the task list, or one item made of it when it has no items.
    Answer(String),
}

impl From<&RulesFileName> for FollowUpList {
    /// The rules file `file` is the task list of a file follow-up.
    fn from(file: &RulesFileName) -> Self {
        Self::File(file.clone())
    }
}

impl std::fmt::Display for FollowUpList {
    /// The list as an error names it: `file <name>`, or `the answer` for a text.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::File(file) => write!(f, "file {file}"),
            Self::Answer(_) => f.write_str("the answer"),
        }
    }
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
    #[error("follow-up task list {0}: {1}")]
    InvalidTaskList(FollowUpList, #[source] TaskListError),
    #[error(
        "follow-up task list {0} has lines that look like items but are not items:\n{1}\nAn item is `[ ] N.M Title` at column 0 under a feature `N. Title`. Write it so, or indent the line to keep it as text."
    )]
    SuspectItems(FollowUpList, String),
    #[error("follow-up task list {0}: {1}")]
    InvalidWorkerSteps(FollowUpList, #[source] WorkerStepsError),
    #[error("agents of team {0}: {1}")]
    InvalidAgents(TeamId, #[source] AgentListError),
}

/// Whether `record` is a failed or timed-out `before_task_closes` record of `commit` for one of `checks`.
pub(super) fn failed_closes(record: &StageCheckRecord, commit: &CommitId, checks: &[CheckName]) -> bool {
    record.stage == StageName::BeforeTaskCloses
        && record.commit == *commit
        && record.outcome != StageCheckOutcome::Passed
        && checks.contains(&record.check)
}

/// The task list of a human's answer `c <text>`: the text as it is when it has items; otherwise one item `1.1`, titled
/// with its first line and holding the other lines, as `agent run` makes a task of plain text.
fn human_task_list(text: &str) -> String {
    if TaskListText::new(text.to_owned()).is_ok_and(|list| list.list().items().next().is_some()) {
        return text.to_owned();
    }
    let (first, rest) = text.split_once('\n').unwrap_or((text, ""));
    let mut indented = String::new();
    for line in rest.lines() {
        indented.push_str("    ");
        indented.push_str(line);
        indented.push('\n');
    }
    format!("1. Follow-up\n[ ] 1.1 {first}\n{indented}")
}

impl Owner {
    /// Whether `follow` is a follow-up of `source` for the failure on `commit` with `checks`: its keyed provenance
    /// matches, or an older follow-up without a key names `source`.
    fn is_follow_up_for(&self, source: &TeamId, follow: &TeamId, commit: &CommitId, checks: &[CheckName]) -> bool {
        let Some(team) = self.parts.state.team(follow) else {
            return false;
        };
        let Some(key) = team.follow_up_key() else {
            return team.follow_up_of() == Some(source);
        };
        key.source == *source
            && key.stage == StageName::BeforeTaskCloses
            && key.commit == *commit
            && checks.contains(&key.check)
    }

    /// The follow-up team that `source` started for the failure on `commit` with `checks`, if the state holds one:
    /// a keyed one first, or a legacy follow-up without a key.
    pub(super) fn matching_follow_up_of(
        &self,
        source: &TeamId,
        commit: &CommitId,
        checks: &[CheckName],
    ) -> Option<TeamId> {
        let teams = self.parts.state.teams();
        let keyed = teams
            .iter()
            .find(|team| team.follow_up_key().is_some() && self.is_follow_up_for(source, team.id(), commit, checks));
        let legacy = || {
            teams
                .iter()
                .find(|team| team.follow_up_key().is_none() && team.follow_up_of() == Some(source))
        };
        keyed.or_else(legacy).map(|team| team.id().clone())
    }

    /// Accepts every source team whose follow-up the state holds and restarts a lost follow-up start.
    ///
    /// # Errors
    /// [`OwnerError`] when the acceptance or a recovered follow-up cannot be recorded.
    pub(in crate::daemon::owner) async fn recover_follow_ups(&mut self) -> Result<(), OwnerError> {
        let mut sources = Vec::new();
        for team in self.parts.state.teams() {
            if let Some(Acceptance::Failed { commit, checks, .. }) = team.acceptance() {
                sources.push((
                    team.id().clone(),
                    team.follow_up_of().is_some(),
                    commit.clone(),
                    checks.clone(),
                ));
            }
        }
        for (source, is_follow_up, commit, checks) in sources {
            if let Some(follow) = self.matching_follow_up_of(&source, &commit, &checks) {
                let notice = self.recovered_follow_up_notice(&source, &follow).await;
                self.accept_by_follow_up(&source, &follow, notice.as_ref().map(|(r, l)| (r, l.clone())))
                    .await?;
            } else if !is_follow_up && !self.watch.follow_up_pending.contains(&source) {
                self.recover_lost_follow_up(&source).await?;
            }
        }
        Ok(())
    }

    /// The failed follow-up check record and list of `source` for its started notice after a restart.
    async fn recovered_follow_up_notice(
        &self,
        source: &TeamId,
        follow: &TeamId,
    ) -> Option<(StageCheckRecord, FollowUpList)> {
        let found = self.parts.state.team(source)?;
        let Acceptance::Failed { commit, checks, .. } = found.acceptance()? else {
            return None;
        };
        let lead = self.lead_of(source).ok()?;
        let answer = match self.parts.store.load_acceptance_question(&lead.task).await {
            Ok(Some(q)) if q.team == *source && q.commit == *commit && q.state == AcceptanceQuestionState::FollowUp => {
                q.refusal
            }
            Ok(_) => None,
            Err(error) => {
                tracing::warn!(event = LogEvent::HistoryRecordIncomplete.as_str(), team = %source, task = %lead.task, error = %error_chain(&error), "the acceptance question of a recovered follow-up source cannot be read; its started notice names the follow-up check");
                None
            }
        };
        let listed = self.closing_checks(source, found.repo());
        let check = match self.parts.state.team(follow).and_then(Team::follow_up_key) {
            Some(key) => key.check.clone(),
            None => listed
                .iter()
                .find(|c| c.on_fail() == OnFail::FollowUpTask && checks.contains(c.name()))?
                .name()
                .clone(),
        };
        let records = match self.parts.store.load_stage_records(&lead.task).await {
            Ok(records) => records,
            Err(error) => {
                tracing::warn!(event = LogEvent::HistoryRecordIncomplete.as_str(), team = %source, task = %lead.task, error = %error_chain(&error), "the stage records of a recovered follow-up source cannot be read; its started notice has no check record");
                return None;
            }
        };
        let record = records
            .into_iter()
            .find(|r| failed_closes(r, commit, checks) && r.check == check)?;
        if let Some(text) = answer {
            return Some((record, FollowUpList::Answer(text)));
        }
        let file = listed
            .iter()
            .find(|c| c.name() == &record.check && c.on_fail() == OnFail::FollowUpTask)?
            .follow_up()?
            .clone();
        Some((record, FollowUpList::File(file)))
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
            self.start_follow_up(source, &lead, &failed, &record, &FollowUpList::File(file))
                .await?;
        }
        Ok(())
    }

    /// Starts the follow-up of `source` from `record` and `list`, accepts it by an existing one, or ignores a pending
    /// one.
    ///
    /// # Errors
    /// [`OwnerError`] when the start cannot be handed to the owner or the question cannot be asked.
    pub(super) async fn start_follow_up(
        &mut self,
        source: &TeamId,
        lead: &Lead,
        failed: &[StageCheckRecord],
        record: &StageCheckRecord,
        list: &FollowUpList,
    ) -> Result<(), OwnerError> {
        let key = FollowUpKey {
            source: source.clone(),
            stage: record.stage,
            check: record.check.clone(),
            commit: record.commit.clone(),
        };
        if let Some(existing) = self.matching_follow_up_of(source, &record.commit, std::slice::from_ref(&record.check))
        {
            self.accept_by_follow_up(source, &existing, Some((record, list.clone())))
                .await?;
            return Ok(());
        }
        if !self.watch.follow_up_pending.insert(source.clone()) {
            return Ok(());
        }
        let request = match self.follow_up_request(source, record, list.clone()).await {
            Ok(request) => request,
            Err(refusal) => {
                self.watch.follow_up_pending.remove(source);
                return self
                    .ask_acceptance_question(source, lead, &record.commit, failed, Some(&refusal.to_string()))
                    .await;
            }
        };
        let (reply, answer) = oneshot::channel();
        if let Err(error) = self.run_request_of(request, reply, Some(key)).await {
            self.watch.follow_up_pending.remove(source);
            return Err(error);
        }
        let (source, failed, record, list) = (source.clone(), failed.to_vec(), record.clone(), list.clone());
        self.watch.follow_up_answers.spawn(async move {
            FollowUpCompletion {
                source,
                failed,
                record,
                list,
                answer: answer.await,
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
        self.settle_follow_up_answer(
            found.source,
            found.failed,
            found.record,
            FollowUpList::File(found.file),
            found.answer,
        )
        .await
    }

    /// Settles the completion of any follow-up start when its answer arrives.
    ///
    /// # Errors
    /// [`OwnerError`] when the acceptance cannot be recorded or the question cannot be asked.
    pub(in crate::daemon::owner) async fn follow_up_completion_done(
        &mut self,
        joined: Result<(tokio::task::Id, FollowUpCompletion), tokio::task::JoinError>,
    ) -> Result<(), OwnerError> {
        let (task, found) = joined.map_err(OwnerError::StageAnswer)?;
        match found.list {
            FollowUpList::File(file) => {
                let answer = FollowUpAnswer {
                    source: found.source,
                    failed: found.failed,
                    record: found.record,
                    file,
                    answer: found.answer,
                };
                self.follow_up_answer_done(Ok((task, answer))).await
            }
            FollowUpList::Answer(text) => {
                self.settle_follow_up_answer(
                    found.source,
                    found.failed,
                    found.record,
                    FollowUpList::Answer(text),
                    found.answer,
                )
                .await
            }
        }
    }

    /// Accepts the source team when the follow-up started, or asks the human with the refusal.
    ///
    /// # Errors
    /// [`OwnerError`] when the acceptance cannot be recorded or the question cannot be asked.
    async fn settle_follow_up_answer(
        &mut self,
        source: TeamId,
        failed: Vec<StageCheckRecord>,
        record: StageCheckRecord,
        list: FollowUpList,
        answer: Result<Result<Reply, Failure>, oneshot::error::RecvError>,
    ) -> Result<(), OwnerError> {
        self.watch.follow_up_pending.remove(&source);
        if !self.parts.state.team(&source).is_some_and(
            |team| matches!(team.acceptance(), Some(Acceptance::Failed { commit, .. }) if commit == &record.commit),
        ) {
            return Ok(());
        }
        let refusal = match answer {
            Ok(Ok(Reply::Started { team, .. })) => {
                if self.accept_by_follow_up(&source, &team, Some((&record, list))).await? {
                    return Ok(());
                }
                format!("team {team} is not the follow-up of this failure")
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

    /// Marks the `c <text>` acceptance sidecar of `source` applied once its follow-up accepts it.
    async fn mark_follow_up_applied(&mut self, source: &TeamId) -> Result<(), OwnerError> {
        let task = self.lead_of(source)?.task;
        let Some(mut current) = self.watch.acceptance_questions.get(&task).cloned() else {
            return Ok(());
        };
        if current.state != AcceptanceQuestionState::FollowUp || current.team != *source || current.applied {
            return Ok(());
        }
        current.applied = true;
        self.put_acceptance_question(&task, Some(current)).await
    }

    /// Accepts `source` by `follow`, notices the start first when given, then closes it as the checks would have.
    /// Returns whether the source is accepted by `follow`.
    pub(super) async fn accept_by_follow_up<L>(
        &mut self,
        source: &TeamId,
        follow: &TeamId,
        notice: Option<(&StageCheckRecord, L)>,
    ) -> Result<bool, OwnerError>
    where
        L: Into<FollowUpList>,
    {
        let state = &self.parts.state;
        let Some(source_team) = state.team(source) else {
            return Ok(false);
        };
        if matches!(source_team.acceptance(), Some(Acceptance::Accepted { by: AcceptanceBy::FollowUp(id), .. }) if id == follow)
        {
            self.mark_follow_up_applied(source).await?;
            return Ok(true);
        }
        let Some(Acceptance::Failed { commit, checks, .. }) = source_team.acceptance() else {
            return Ok(false);
        };
        if !self.is_follow_up_for(source, follow, commit, checks) {
            return Ok(false);
        }
        let now = Timestamp::now(&self.parts.clock)?;
        if let Some((record, list)) = notice {
            self.tell_follow_up_started(source, follow, record, &list.into(), now)?;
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
        self.mark_follow_up_applied(source).await?;
        Ok(true)
    }

    /// Tells the human that `follow` started to follow up the failed check `record` of `source`.
    fn tell_follow_up_started(
        &self,
        source: &TeamId,
        follow: &TeamId,
        record: &StageCheckRecord,
        list: &FollowUpList,
        now: Timestamp,
    ) -> Result<(), OwnerError> {
        let lead = self.lead_of(source)?;
        let list_text = match list {
            FollowUpList::File(file) => format!("rules/{}/{}", lead.repo.as_str(), file.as_str()),
            FollowUpList::Answer(_) => "from your answer after c)".to_owned(),
        };
        let values = Variables::new()
            .with("team", follow.as_str())
            .and_then(|v| v.with("check", record.check.as_str()))
            .and_then(|v| v.with("source", source.as_str()))
            .and_then(|v| v.with("stage", StageName::BeforeTaskCloses.as_str()))
            .and_then(|v| v.with("outcome", record.outcome.as_str()))
            .and_then(|v| v.with("commit", record.commit.as_str()))
            .and_then(|v| v.with("list", list_text.as_str()));
        self.tell_human_notice(AutopilotNotice::FollowUpStarted, values, &lead, now, |v, c| {
            let text = self.parts.team_texts.render(TeamPrompt::NoticeFollowUpStarted, v)?;
            Ok(layout_notification(AutopilotNotice::FollowUpStarted.kind(), c, &text)?)
        });
        Ok(())
    }

    /// The request of a follow-up of `source` from `record` and `list`; a before-close start makes it.
    ///
    /// # Errors
    /// A [`FollowUpRefusal`] when a part of the start cannot be made.
    pub(super) async fn follow_up_request(
        &self,
        source: &TeamId,
        record: &StageCheckRecord,
        list: impl Into<FollowUpList>,
    ) -> Result<RunRequest, FollowUpRefusal> {
        let list: FollowUpList = list.into();
        let found = self.parts.state.team(source);
        let found = found.ok_or_else(|| FollowUpRefusal::TeamGone(source.clone()))?;
        let repo = found.repo().clone();
        let checkout = self.checkout_of_repo(&repo).await;
        let checkout = checkout.ok_or_else(|| FollowUpRefusal::NoCheckout(repo.clone()))?;
        let text = match &list {
            FollowUpList::File(file) => {
                let rules = self.parts.store.home().rules_dir();
                let path = rules.join(repo.as_str()).join(file.as_str());
                tokio::fs::read_to_string(&path)
                    .await
                    .map_err(|e| FollowUpRefusal::Unreadable(path.clone(), error_chain(&e)))?
            }
            FollowUpList::Answer(text) => human_task_list(text),
        };
        let output = read_log_tail(record.log.as_path())
            .await
            .map_err(|e| FollowUpRefusal::LogUnreadable(record.check.clone(), error_chain(&e)))?;
        let lines: Vec<&str> = output.lines().collect();
        let (check, outcome, commit) = (record.check.as_str(), record.outcome.as_str(), record.commit.as_str());
        let header = format!("Follow-up of team {source}: check {check} {outcome} on {commit}. Its output:");
        let task_list_text = agent_core::follow_up::task_list_with_output(&text, &header, &lines);
        let task_list =
            TaskListText::new(task_list_text).map_err(|e| FollowUpRefusal::InvalidTaskList(list.clone(), e))?;
        let suspect = suspect_item_lines(task_list.text());
        if !suspect.is_empty() {
            let rows: Vec<String> = suspect
                .iter()
                .map(|l| format!("  line {}: {}", l.line, l.text))
                .collect();
            return Err(FollowUpRefusal::SuspectItems(list.clone(), rows.join("\n")));
        }
        for item in task_list.list().items() {
            task_list
                .list()
                .worker_steps(item.id)
                .map_err(|e| FollowUpRefusal::InvalidWorkerSteps(list.clone(), e))?;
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
