//! The follow-up team of a failed `follow_up_task` check: the check's file with the output quoted, and the source agents.

use std::path::PathBuf;

use agent_core::config::{CheckName, OnFail, RepoName, RulesFileName, StageName};
use agent_core::ids::{TaskId, TeamId};
use agent_core::kinds::Role;
use agent_core::log::LogEvent;
use agent_core::prompt::{TeamPrompt, Variables};
use agent_core::protocol::{AgentList, AgentListError, Failure, Reply, RunRequest};
use agent_core::state::{
    Acceptance, AcceptanceBy, AcceptanceQuestionState, CommitId, FollowUpKey, PrNumber, StageCheckOutcome,
    StageCheckRecord, TaskListText, Team, Timestamp,
};
use agent_core::task_list::{
    ListCheckError, ProducedError, TaskListError, WorkerStepsError, check_like_run, suspect_rows,
};
use agent_runtime::process::error_chain;
use tokio::sync::oneshot;

use super::super::stage_output::read_log_tail;
use super::super::teams::Look;
use super::{AutopilotNotice, Lead, Owner, OwnerError, layout_notification};

/// The answer of a follow-up start: source team, failed checks, check, task-list source and reply or lost channel.
#[derive(Debug)]
pub(in crate::daemon::owner) struct FollowUpCompletion {
    /// The team whose failed check the follow-up is for.
    pub(super) source: TeamId,
    /// The other failed records of the same job, carried for the brief; empty for an after-merge start.
    pub(super) failed: Vec<StageCheckRecord>,
    /// The failed check record the follow-up is for.
    pub(super) record: StageCheckRecord,
    /// The task list the follow-up team is started with.
    pub(super) list: FollowUpList,
    /// The daemon's answer to the start; `Err` when the owner dropped the request before it answered.
    pub(super) answer: Result<Result<Reply, Failure>, oneshot::error::RecvError>,
}

/// The merged pull request an after-merge follow-up starts for, and the task that published it; kept by the owner
/// from the start until the answer of the start arrives.
#[derive(Debug, Clone)]
pub(in crate::daemon::owner) struct MergedStart {
    /// The merged pull request whose check failed; the brief names it.
    pub(super) pr: PrNumber,
    /// The task that published the pull request: its stage records hold the failed check.
    pub(super) publisher: TaskId,
}

/// The task list of a follow-up: a check's file or the text the human wrote after `c`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::daemon::owner) enum FollowUpList {
    /// The file `follow_up` of the rules directory of the repository.
    File(RulesFileName),
    /// The human's text, which is the task list, or one item made of it when it has no items.
    Answer(String),
}

impl FollowUpList {
    /// The list as an error names it: `file <name>`, or `the answer` for a text.
    fn name(&self) -> String {
        match self {
            Self::File(file) => format!("file {file}"),
            Self::Answer(_) => "the answer".to_owned(),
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
    InvalidTaskList(String, #[source] TaskListError),
    #[error(
        "follow-up task list {0} has lines that look like items but are not items:\n{1}\nAn item is `[ ] N.M Title` at column 0 under a feature `N. Title`. Write it so, or indent the line to keep it as text."
    )]
    SuspectItems(String, String),
    #[error("follow-up task list {0}: {1}")]
    InvalidWorkerSteps(String, #[source] WorkerStepsError),
    #[error("follow-up task list {0}: {1}")]
    InvalidProduced(String, #[source] ProducedError),
    #[error("agents of team {0}: {1}")]
    InvalidAgents(TeamId, #[source] AgentListError),
}

impl FollowUpRefusal {
    /// Maps a [`ListCheckError`] from [`check_like_run`] onto the refusal variant for `name`.
    fn from_check(name: String, error: ListCheckError) -> Self {
        match error {
            ListCheckError::Parse(source) => Self::InvalidTaskList(name, source),
            ListCheckError::SuspectItems(suspect) => Self::SuspectItems(name, suspect_rows(&suspect)),
            ListCheckError::WorkerSteps(source) => Self::InvalidWorkerSteps(name, source),
            ListCheckError::Produced(source) => Self::InvalidProduced(name, source),
        }
    }
}

/// Whether `record` is a failed or timed-out `before_task_closes` record of `commit` for one of `checks`.
pub(super) fn failed_closes(record: &StageCheckRecord, commit: &CommitId, checks: &[CheckName]) -> bool {
    record.stage == StageName::BeforeTaskCloses
        && record.commit == *commit
        && record.outcome != StageCheckOutcome::Passed
        && checks.contains(&record.check)
}

/// The answer as a task list: kept when it parses with items, else one `1.1` item holding its lines; a text that
/// looks like a structured list but does not parse is refused.
fn human_task_list(text: &str) -> Result<String, TaskListError> {
    let list = TaskListText::new(text.to_owned())?;
    if list.list().items().next().is_some() {
        return Ok(text.to_owned());
    }
    let (first, rest) = text.split_once('\n').unwrap_or((text, ""));
    let body = rest.trim_end_matches('\n').replace('\n', "\n    ");
    if body.is_empty() {
        Ok(format!("1. Follow-up\n[ ] 1.1 {first}\n"))
    } else {
        Ok(format!("1. Follow-up\n[ ] 1.1 {first}\n    {body}\n"))
    }
}

impl Owner {
    /// Whether `follow` matches `source`, `commit` and `checks` by its key, or by `follow_up_of` without a key.
    fn is_follow_up_for(&self, source: &TeamId, follow: &TeamId, commit: &CommitId, checks: &[CheckName]) -> bool {
        self.parts.state.team(follow).is_some_and(|team| {
            team.follow_up_key().map_or(team.follow_up_of() == Some(source), |key| {
                key.source == *source
                    && key.stage == StageName::BeforeTaskCloses
                    && key.commit == *commit
                    && checks.contains(&key.check)
            })
        })
    }

    /// The follow-up of `source` for the failure on `commit` and `checks`: a keyed one first, else a legacy one.
    pub(super) fn matching_follow_up(
        &self,
        source: &TeamId,
        commit: &CommitId,
        checks: &[CheckName],
    ) -> Option<TeamId> {
        let teams = self.parts.state.teams();
        let keyed = teams
            .iter()
            .find(|t| t.follow_up_key().is_some() && self.is_follow_up_for(source, t.id(), commit, checks));
        let legacy = teams
            .iter()
            .find(|t| t.follow_up_key().is_none() && t.follow_up_of() == Some(source));
        keyed.or(legacy).map(|t| t.id().clone())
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
            if let Some(follow) = self.matching_follow_up(&source, &commit, &checks) {
                let notice = self.recovered_notice(&source, &follow).await;
                self.accept_by_follow_up(&source, &follow, notice.as_ref().map(|(r, l)| (r, l.clone())))
                    .await?;
            } else if !is_follow_up && !self.watch.follow_up_pending.contains(&source) {
                self.recover_lost_follow_up(&source).await?;
            }
        }
        Ok(())
    }

    /// The failed follow-up check record and list of `source` for its started notice after a restart.
    async fn recovered_notice(&self, source: &TeamId, follow: &TeamId) -> Option<(StageCheckRecord, FollowUpList)> {
        let found = self.parts.state.team(source)?;
        let Acceptance::Failed { commit, checks, .. } = found.acceptance()? else {
            return None;
        };
        let (lead, listed) = (self.lead_of(source).ok()?, self.closing_checks(source, found.repo()));
        let key = self.parts.state.team(follow).and_then(Team::follow_up_key);
        let check = match key {
            Some(key) => listed.iter().find(|c| c.name() == &key.check)?,
            None => listed
                .iter()
                .find(|c| c.on_fail() == OnFail::FollowUpTask && checks.contains(c.name()))?,
        };
        let answer = match self.parts.store.load_acceptance_question(&lead.task).await {
            Ok(question) => question
                .filter(|q| q.team == *source && q.commit == *commit && q.state == AcceptanceQuestionState::FollowUp)
                .and_then(|q| q.follow_up_text),
            Err(error) => {
                tracing::warn!(event = LogEvent::HistoryRecordIncomplete.as_str(), team = %source, task = %lead.task, error = %error_chain(&error), "the acceptance question of a recovered follow-up source cannot be read; its started notice names the follow-up check");
                None
            }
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
            .find(|r| failed_closes(r, commit, checks) && r.check == *check.name())?;
        match answer {
            Some(text) => Some((record, FollowUpList::Answer(text))),
            None => Some((record, FollowUpList::File(check.follow_up()?.clone()))),
        }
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
                    .ask_acceptance_question(source, &lead, &commit, &[], Some(&checks), Some(&refusal))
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
                .ask_acceptance_question(source, &lead, &commit, &[], Some(&checks), Some(refusal))
                .await;
        }
        if let Some((record, file)) = failed.iter().find_map(|r| {
            listed
                .iter()
                .find(|c| c.name() == &r.check && c.on_fail() == OnFail::FollowUpTask)
                .and_then(|c| c.follow_up().map(|f| (r.clone(), f.clone())))
        }) {
            self.start_follow_up(source, &lead, &failed, &record, FollowUpList::File(file))
                .await?;
        }
        Ok(())
    }

    /// Starts the follow-up of `source` from `record` and `list`, accepts it by an existing one, or ignores pending.
    ///
    /// # Errors
    /// [`OwnerError`] when the start cannot be handed to the owner or the question cannot be asked.
    pub(super) async fn start_follow_up(
        &mut self,
        source: &TeamId,
        lead: &Lead,
        failed: &[StageCheckRecord],
        record: &StageCheckRecord,
        list: FollowUpList,
    ) -> Result<(), OwnerError> {
        let key = FollowUpKey {
            source: source.clone(),
            stage: record.stage,
            check: record.check.clone(),
            commit: record.commit.clone(),
        };
        if let Some(existing) = self.matching_follow_up(source, &record.commit, std::slice::from_ref(&record.check)) {
            self.accept_by_follow_up(source, &existing, Some((record, list)))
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
                    .ask_acceptance_question(source, lead, &record.commit, failed, None, Some(&refusal.to_string()))
                    .await;
            }
        };
        let (reply, answer) = oneshot::channel();
        if let Err(error) = self.run_request_of(request, reply, Some(key)).await {
            self.watch.follow_up_pending.remove(source);
            return Err(error);
        }
        let (source, failed, record) = (source.clone(), failed.to_vec(), record.clone());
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

    /// Settles the completion of a follow-up start when its answer arrives.
    ///
    /// # Errors
    /// [`OwnerError`] when the acceptance cannot be recorded or the question cannot be asked.
    pub(in crate::daemon::owner) async fn follow_up_answer_done(
        &mut self,
        joined: Result<(tokio::task::Id, FollowUpCompletion), tokio::task::JoinError>,
    ) -> Result<(), OwnerError> {
        let (_, found) = joined.map_err(OwnerError::StageAnswer)?;
        if found.record.stage == StageName::AfterPrMerged {
            return Box::pin(self.after_merge_follow_up_done(found)).await;
        }
        let (source, failed) = (found.source, found.failed);
        let (record, list, answer) = (found.record, found.list, found.answer);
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
        let question = self.ask_acceptance_question(&source, &lead, &record.commit, &failed, None, Some(&refusal));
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
    pub(super) async fn accept_by_follow_up(
        &mut self,
        source: &TeamId,
        follow: &TeamId,
        notice: Option<(&StageCheckRecord, FollowUpList)>,
    ) -> Result<bool, OwnerError> {
        let state = &self.parts.state;
        match state.team(source).and_then(Team::acceptance) {
            Some(Acceptance::Accepted {
                by: AcceptanceBy::FollowUp(id),
                ..
            }) if id == follow => {
                self.mark_follow_up_applied(source).await?;
                return Ok(true);
            }
            Some(Acceptance::Failed { commit, checks, .. })
                if self.is_follow_up_for(source, follow, commit, checks) => {}
            _ => return Ok(false),
        }
        let now = Timestamp::now(&self.parts.clock)?;
        if let Some((record, list)) = notice {
            self.tell_follow_up_started(source, follow, record, &list, now)?;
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
        list: FollowUpList,
    ) -> Result<RunRequest, FollowUpRefusal> {
        self.follow_up_request_for(source, record, list, None).await
    }

    /// [`Self::follow_up_request`] for a follow-up that may name the merged pull request `pr` in its brief.
    ///
    /// # Errors
    /// A [`FollowUpRefusal`] when a part of the start cannot be made.
    pub(super) async fn follow_up_request_for(
        &self,
        source: &TeamId,
        record: &StageCheckRecord,
        list: FollowUpList,
        pr: Option<PrNumber>,
    ) -> Result<RunRequest, FollowUpRefusal> {
        let found = self.parts.state.team(source);
        let found = found.ok_or_else(|| FollowUpRefusal::TeamGone(source.clone()))?;
        let repo = found.repo().clone();
        let text = match &list {
            FollowUpList::File(file) => {
                let rules = self.parts.store.home().rules_dir();
                let path = rules.join(repo.as_str()).join(file.as_str());
                tokio::fs::read_to_string(&path)
                    .await
                    .map_err(|e| FollowUpRefusal::Unreadable(path.clone(), error_chain(&e)))?
            }
            FollowUpList::Answer(text) => {
                human_task_list(text).map_err(|e| FollowUpRefusal::InvalidTaskList(list.name(), e))?
            }
        };
        let output = read_log_tail(record.log.as_path())
            .await
            .map_err(|e| FollowUpRefusal::LogUnreadable(record.check.clone(), error_chain(&e)))?;
        let lines: Vec<&str> = output.lines().collect();
        let (check, outcome, commit) = (record.check.as_str(), record.outcome.as_str(), record.commit.as_str());
        let merged = pr.map_or_else(String::new, |pr| format!(", after the merge of pull request {pr}"));
        let header = format!("Follow-up of team {source}: check {check} {outcome} on {commit}{merged}. Its output:");
        let task_list_text = agent_core::follow_up::task_list_with_output(&text, &header, &lines);
        let agents = team_roster_agents(found).map_err(|e| FollowUpRefusal::InvalidAgents(source.clone(), e))?;
        let coordinator = found.crew().coordinator().map(|member| member.agent().agent_name());
        self.team_run_request(
            source,
            &list.name(),
            task_list_text,
            agents,
            CoordinatorChoice::Explicit(coordinator),
        )
        .await
    }

    /// Builds a [`RunRequest`] using `source`'s repository, checkout and merge mode, checking `text` with
    /// [`check_like_run`] and choosing the coordinator according to `coordinator`.
    ///
    /// # Errors
    /// A [`FollowUpRefusal`] when `source` or its checkout is gone or `text` fails `agent run` checks.
    pub(super) async fn team_run_request(
        &self,
        source: &TeamId,
        list_name: &str,
        text: String,
        agents: AgentList,
        coordinator: CoordinatorChoice,
    ) -> Result<RunRequest, FollowUpRefusal> {
        let found = self
            .parts
            .state
            .team(source)
            .ok_or_else(|| FollowUpRefusal::TeamGone(source.clone()))?;
        let repo = found.repo().clone();
        let merge = found.merge();
        let checkout = self
            .checkout_of_repo(&repo)
            .await
            .ok_or_else(|| FollowUpRefusal::NoCheckout(repo.clone()))?;
        let parsed = check_like_run(&text).map_err(|e| FollowUpRefusal::from_check(list_name.to_owned(), e))?;
        let coordinator = match coordinator {
            CoordinatorChoice::Explicit(chosen) => chosen,
            CoordinatorChoice::ListOrFirst => parsed.coordinator().cloned().or_else(|| {
                (agents.as_slice().len() > 1)
                    .then(|| agents.as_slice().first().cloned())
                    .flatten()
            }),
        };
        let task_list =
            TaskListText::new(text).map_err(|e| FollowUpRefusal::InvalidTaskList(list_name.to_owned(), e))?;
        Ok(RunRequest {
            allow_unpushed_base: false,
            repo,
            checkout,
            agents,
            task_list,
            coordinator,
            merge,
        })
    }
}

/// How [`Owner::team_run_request`] picks the `coordinator` field of the [`RunRequest`].
pub(super) enum CoordinatorChoice {
    /// Use the explicit coordinator (`None` for a solo team or automatic selection).
    Explicit(Option<agent_core::ids::AgentName>),
    /// Use the task list's `Coordinator:` line, or the first requested agent when starting a multi-agent team.
    ListOrFirst,
}

/// The roster of `team`, coordinator first, deduplicated into an [`AgentList`].
pub(super) fn team_roster_agents(team: &Team) -> Result<AgentList, AgentListError> {
    let mut names = Vec::new();
    for (role, m) in team.crew().roster() {
        let name = m.agent().agent_name();
        if matches!(role, Role::Solo | Role::Coordinator | Role::Member | Role::Worker) && !names.contains(&name) {
            names.push(name);
        }
    }
    AgentList::try_from(names)
}

#[cfg(test)]
mod tests;
