//! The follow-up team of a failed `follow_up_task` check: the check's file with the output quoted, and the source agents.

use std::path::PathBuf;

use agent_core::config::{CheckName, OnFail, RepoName, RulesFileName, StageName};
use agent_core::ids::{AgentName, TeamId};
use agent_core::kinds::Role;
use agent_core::log::LogEvent;
use agent_core::prompt::{TeamPrompt, Variables};
use agent_core::protocol::{AgentList, AgentListError, Failure, Reply, RunRequest};
use agent_core::state::{
    Acceptance, AcceptanceBy, CommitId, PrNumber, StageCheckOutcome, StageCheckRecord, TaskListText, Team, Timestamp,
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

/// Where the task list of a follow-up team comes from: the file that a check names, or the text that the human wrote
/// after `c` in a question.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::daemon::owner) enum FollowUpList {
    /// The file `follow_up` of the rules directory of the repository.
    File(RulesFileName),
    /// The human's text, which is the task list, or one item made of it when it has no items.
    Answer(String),
}

impl From<RulesFileName> for FollowUpList {
    /// A rules file `follow_up` is the list `File`; a file name needs no other checks here.
    fn from(file: RulesFileName) -> Self {
        Self::File(file)
    }
}

impl FollowUpList {
    /// The list as the human reads it in a notice: the file's name, or `your answer` for a text.
    fn label(&self) -> String {
        match self {
            Self::File(file) => file.as_str().to_owned(),
            Self::Answer(_) => "your answer".to_owned(),
        }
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

/// The answer of a follow-up start that is not a before-close start from a file: the list it was made from, and the
/// pull request of an after-merge failure.
#[derive(Debug)]
pub(in crate::daemon::owner) struct FollowUpStart {
    source: TeamId,
    failed: Vec<StageCheckRecord>,
    record: StageCheckRecord,
    list: FollowUpList,
    pr: Option<PrNumber>,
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
fn failed_closes(record: &StageCheckRecord, commit: &CommitId, checks: &[CheckName]) -> bool {
    record.stage == StageName::BeforeTaskCloses
        && record.commit == *commit
        && record.outcome != StageCheckOutcome::Passed
        && checks.contains(&record.check)
}

/// The task list of a human's answer `c <text>`: the text as it is when it has items; otherwise one item `1.1`, titled
/// with its first line and holding the other lines, as `agent run` makes a task of plain text.
fn human_task_list(text: &str) -> String {
    // A text whose lines do not read as items is plain text; a text that stays invalid is refused when the list is read.
    match TaskListText::new(text.to_owned()) {
        Ok(list) if list.list().items().next().is_some() => return text.to_owned(),
        Ok(_) | Err(_) => {}
    }
    let mut lines = text.lines();
    let first = lines.next().unwrap_or("");
    let rest = lines.fold(String::new(), |mut rest, line| {
        rest.push_str("    ");
        rest.push_str(line);
        rest.push('\n');
        rest
    });
    format!("1. Follow-up\n[ ] 1.1 {first}\n{rest}")
}

impl Owner {
    /// The follow-up team that `source` started, if the state holds one.
    pub(super) fn follow_up_team_of(&self, source: &TeamId) -> Option<TeamId> {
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
                self.accept_by_follow_up(&source, &follow, notice.as_ref().map(|(r, l)| (r, l)))
                    .await?;
            } else if !is_follow_up && !self.watch.follow_up_pending.contains(&source) {
                self.recover_lost_follow_up(&source).await?;
            }
        }
        Ok(())
    }

    /// The failed follow-up check record and list of `source` for its started notice after a restart.
    async fn recovered_follow_up_notice(&self, source: &TeamId) -> Option<(StageCheckRecord, FollowUpList)> {
        let found = self.parts.state.team(source)?;
        let Acceptance::Failed { commit, checks, .. } = found.acceptance()? else {
            return None;
        };
        let listed = self.closing_checks(source, found.repo());
        let check = listed
            .iter()
            .find(|c| c.on_fail() == OnFail::FollowUpTask && checks.contains(c.name()))?;
        let list = FollowUpList::File(check.follow_up()?.clone());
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
        Some((record, list))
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
            self.start_follow_up(source, &lead, &failed, &record, &FollowUpList::File(file), None)
                .await?;
        }
        Ok(())
    }

    /// Starts the follow-up of `source` from `record` and `list`, accepts it by an existing one, or ignores a pending
    /// one. A before-close start (`pr` is `None`) asks the human about its refusal as an acceptance question; an
    /// after-merge start (`pr` is the merged pull request) asks about its refusal as an after-merge question and never
    /// accepts the source team.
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
        pr: Option<PrNumber>,
    ) -> Result<(), OwnerError> {
        match pr {
            None => {
                if let Some(existing) = self.follow_up_team_of(source) {
                    return self.accept_by_follow_up(source, &existing, Some((record, list))).await;
                }
            }
            Some(_) => {
                if self.follow_up_team_of(source).is_some() {
                    return Ok(());
                }
            }
        }
        if !self.watch.follow_up_pending.insert(source.clone()) {
            return Ok(());
        }
        let request = match self.follow_up_request_for(source, record, list, pr).await {
            Ok(request) => request,
            Err(refusal) => {
                self.watch.follow_up_pending.remove(source);
                return self
                    .ask_refused_follow_up(source, lead, record, pr, failed, &refusal.to_string())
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
        let (source, failed, record) = (source.clone(), failed.to_vec(), record.clone());
        match (pr, list) {
            (None, FollowUpList::File(file)) => {
                let file = file.clone();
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
            }
            (pr, list) => {
                let list = list.clone();
                self.watch.follow_up_starts.spawn(async move {
                    let answer = answer.await;
                    FollowUpStart {
                        source,
                        failed,
                        record,
                        list,
                        pr,
                        answer,
                    }
                });
            }
        }
        Ok(())
    }

    /// Accepts the source team when the follow-up started, or asks the human with the refusal; for a file start.
    ///
    /// # Errors
    /// [`OwnerError`] when the acceptance cannot be recorded or the question cannot be asked.
    pub(in crate::daemon::owner) async fn follow_up_answer_done(
        &mut self,
        joined: Result<(tokio::task::Id, FollowUpAnswer), tokio::task::JoinError>,
    ) -> Result<(), OwnerError> {
        let (_, found) = joined.map_err(OwnerError::StageAnswer)?;
        self.settle_follow_up(
            found.source,
            found.failed,
            found.record,
            FollowUpList::File(found.file),
            None,
            found.answer,
        )
        .await
    }

    /// Settles a follow-up start that is not a file start: see [`Owner::follow_up_answer_done`].
    ///
    /// # Errors
    /// [`OwnerError`] when the acceptance cannot be recorded or the question cannot be asked.
    pub(in crate::daemon::owner) async fn follow_up_start_done(
        &mut self,
        joined: Result<(tokio::task::Id, FollowUpStart), tokio::task::JoinError>,
    ) -> Result<(), OwnerError> {
        let (_, found) = joined.map_err(OwnerError::StageAnswer)?;
        self.settle_follow_up(
            found.source,
            found.failed,
            found.record,
            found.list,
            found.pr,
            found.answer,
        )
        .await
    }

    /// Settles the answer of a follow-up start: the started follow-up accepts or notices, a refused one is asked again.
    async fn settle_follow_up(
        &mut self,
        source: TeamId,
        failed: Vec<StageCheckRecord>,
        record: StageCheckRecord,
        list: FollowUpList,
        pr: Option<PrNumber>,
        answer: Result<Result<Reply, Failure>, oneshot::error::RecvError>,
    ) -> Result<(), OwnerError> {
        self.watch.follow_up_pending.remove(&source);
        let waiting = match pr {
            None => self.parts.state.team(&source).is_some_and(
                |team| matches!(team.acceptance(), Some(Acceptance::Failed { commit, .. }) if commit == &record.commit),
            ),
            Some(_) => self.parts.state.team(&source).is_some(),
        };
        if !waiting {
            return Ok(());
        }
        let refusal = match answer {
            Ok(Ok(Reply::Started { team, .. })) => {
                return self.follow_up_started(&source, &team, pr, &record, &list).await;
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
        self.ask_refused_follow_up(&source, &lead, &record, pr, &failed, &refusal)
            .await
    }

    /// Tells the human of a started follow-up: an acceptance accepts the source team; an after-merge start only notices.
    async fn follow_up_started(
        &mut self,
        source: &TeamId,
        follow: &TeamId,
        pr: Option<PrNumber>,
        record: &StageCheckRecord,
        list: &FollowUpList,
    ) -> Result<(), OwnerError> {
        if pr.is_some() {
            let now = Timestamp::now(&self.parts.clock)?;
            self.tell_follow_up_started(source, follow, record, list, now)
        } else {
            self.accept_by_follow_up(source, follow, Some((record, list))).await
        }
    }

    /// Asks the human about a refused follow-up start: an acceptance question for a before-close start, an after-merge
    /// question otherwise.
    ///
    /// # Errors
    /// [`OwnerError`] when the question cannot be asked.
    async fn ask_refused_follow_up(
        &mut self,
        source: &TeamId,
        lead: &Lead,
        record: &StageCheckRecord,
        pr: Option<PrNumber>,
        failed: &[StageCheckRecord],
        refusal: &str,
    ) -> Result<(), OwnerError> {
        match pr {
            None => {
                self.ask_acceptance_question(source, lead, &record.commit, failed, Some(refusal))
                    .await
            }
            Some(pr) => {
                self.ask_after_merge_or_notify(source, lead, pr, failed, Some(refusal))
                    .await
            }
        }
    }

    /// Accepts `source` by `follow`, notices the start first when given, then closes it as the checks would have.
    async fn accept_by_follow_up<L>(
        &mut self,
        source: &TeamId,
        follow: &TeamId,
        notice: Option<(&StageCheckRecord, &L)>,
    ) -> Result<(), OwnerError>
    where
        L: Clone + Into<FollowUpList>,
    {
        let state = &self.parts.state;
        let failed = state
            .team(source)
            .is_some_and(|t| matches!(t.acceptance(), Some(Acceptance::Failed { .. })));
        if !failed {
            return Ok(());
        }
        let now = Timestamp::now(&self.parts.clock)?;
        if let Some((record, list)) = notice {
            let list: FollowUpList = list.clone().into();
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
        Ok(())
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
        let values = Variables::new()
            .with("team", follow.as_str())
            .and_then(|v| v.with("check", record.check.as_str()))
            .and_then(|v| v.with("source", source.as_str()))
            .and_then(|v| v.with("stage", StageName::BeforeTaskCloses.as_str()))
            .and_then(|v| v.with("outcome", record.outcome.as_str()))
            .and_then(|v| v.with("commit", record.commit.as_str()))
            .and_then(|v| v.with("repo", lead.repo.as_str()))
            .and_then(|v| v.with("file", list.label()));
        self.tell_human_notice(AutopilotNotice::FollowUpStarted, values, &lead, now, |v, c| {
            let text = self.parts.team_texts.render(TeamPrompt::NoticeFollowUpStarted, v)?;
            Ok(layout_notification(AutopilotNotice::FollowUpStarted.kind(), c, &text)?)
        });
        Ok(())
    }

    /// The request of a follow-up of `source` from `record` and the file `file`, as a before-close start makes it.
    ///
    /// # Errors
    /// A [`FollowUpRefusal`] when a part of the start cannot be made.
    #[cfg(test)]
    pub(super) async fn follow_up_request(
        &self,
        source: &TeamId,
        record: &StageCheckRecord,
        file: &RulesFileName,
    ) -> Result<RunRequest, FollowUpRefusal> {
        self.follow_up_request_for(source, record, &FollowUpList::File(file.clone()), None)
            .await
    }

    /// The request of a follow-up of `source` from `record` and `list`; `pr` is the merged pull request of an
    /// after-merge failure, whose brief names it.
    ///
    /// # Errors
    /// A [`FollowUpRefusal`] when a part of the start cannot be made.
    pub(super) async fn follow_up_request_for(
        &self,
        source: &TeamId,
        record: &StageCheckRecord,
        list: &FollowUpList,
        pr: Option<PrNumber>,
    ) -> Result<RunRequest, FollowUpRefusal> {
        let found = self.parts.state.team(source);
        let found = found.ok_or_else(|| FollowUpRefusal::TeamGone(source.clone()))?;
        let repo = found.repo().clone();
        let checkout = self.checkout_of_repo(&repo).await;
        let checkout = checkout.ok_or_else(|| FollowUpRefusal::NoCheckout(repo.clone()))?;
        let text = match list {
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
        let subject = match pr {
            None => format!("check {check} {outcome} on {commit}"),
            Some(pr) => format!("after_pr_merged check {check} {outcome} on {commit} (pull request #{pr})"),
        };
        let header = format!("Follow-up of team {source}: {subject}. Its output:");
        let block = agent_core::follow_up::task_list_with_output(&text, &header, &lines);
        let task_list = TaskListText::new(block).map_err(|e| FollowUpRefusal::InvalidTaskList(list.clone(), e))?;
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
