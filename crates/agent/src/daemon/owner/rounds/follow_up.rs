//! The follow-up team of a failed `follow_up_task` check. Its task list is the file the check names, with the check's
//! output quoted in its brief; it has the agents of the team whose acceptance failed. That team is accepted by the
//! follow-up once the follow-up starts, and a refused start asks the human instead.

use agent_core::config::{CheckName, OnFail, RulesFileName, StageName};
use agent_core::ids::TeamId;
use agent_core::kinds::Role;
use agent_core::log::LogEvent;
use agent_core::prompt::{TeamPrompt, Variables};
use agent_core::protocol::{AgentList, Failure, Reply, RunRequest};
use agent_core::state::{
    Acceptance, AcceptanceBy, CommitId, StageCheckOutcome, StageCheckRecord, TaskListText, Timestamp,
};
use agent_runtime::process::error_chain;
use tokio::sync::oneshot;

use super::super::stage_output::read_log_tail;
use super::super::teams::{FollowUpOf, Look};
use super::{AutopilotNotice, Lead, Owner, OwnerError, layout_notification};

/// What the notice that a follow-up started names: the failed check, its outcome and commit, and the task list file.
#[derive(Debug, Clone)]
struct FollowUpNotice {
    /// The failed check that asked for the follow-up.
    check: CheckName,
    /// How the check ended.
    outcome: StageCheckOutcome,
    /// The base commit whose check failed.
    commit: CommitId,
    /// The file under `rules/<repo>/` that holds the follow-up task list.
    file: RulesFileName,
}

/// The answer of a follow-up start, as the task that awaits it returns it to the owner.
#[derive(Debug)]
pub(in crate::daemon::owner) struct FollowUpAnswer {
    /// The team whose failed acceptance asked for the follow-up.
    source: TeamId,
    /// The commit of the base branch whose checks failed.
    commit: CommitId,
    /// The checks that failed on `commit`, as the question for the human lists them when the start is refused.
    failed: Vec<StageCheckRecord>,
    /// What the notice of the started follow-up tells the human.
    notice: FollowUpNotice,
    /// The reply of the start, or the lost channel when the owner dropped the request before it answered.
    answer: Result<Result<Reply, Failure>, oneshot::error::RecvError>,
}

impl Owner {
    /// The follow-up team that `source` started, if the state holds one.
    fn follow_up_team_of(&self, source: &TeamId) -> Option<TeamId> {
        self.parts
            .state
            .teams()
            .iter()
            .find(|team| team.follow_up_of() == Some(source))
            .map(|team| team.id().clone())
    }

    /// Accepts every source team whose follow-up team the state holds and whose acceptance was not recorded before the
    /// daemon stopped, so a restart starts no second follow-up.
    ///
    /// # Errors
    /// [`OwnerError`] when the acceptance cannot be recorded or the source team cannot be closed.
    pub(in crate::daemon::owner) async fn recover_follow_ups(&mut self) -> Result<(), OwnerError> {
        let mut pending = Vec::new();
        for team in self.parts.state.teams() {
            let Some(source) = team.follow_up_of() else {
                continue;
            };
            let failed = self
                .parts
                .state
                .team(source)
                .is_some_and(|found| matches!(found.acceptance(), Some(Acceptance::Failed { .. })));
            if failed {
                pending.push((source.clone(), team.id().clone()));
            }
        }
        for (source, follow) in pending {
            let notice = self.recovered_follow_up_notice(&source).await;
            self.accept_by_follow_up(&source, &follow, notice.as_ref()).await?;
        }
        Ok(())
    }

    /// The notice values of `source`'s follow-up when a restart recovers the acceptance from the state, if the
    /// configuration and the stage records still name the failed follow-up check.
    async fn recovered_follow_up_notice(&self, source: &TeamId) -> Option<FollowUpNotice> {
        let Some(found) = self.parts.state.team(source) else {
            return None;
        };
        let Some(Acceptance::Failed { commit, checks, .. }) = found.acceptance().cloned() else {
            return None;
        };
        let repo = found.repo().clone();
        let Some((check, file)) = self.parts.settings.config_for(&repo).repo(&repo).and_then(|repo| {
            repo.stages()
                .checks(StageName::BeforeTaskCloses)
                .iter()
                .find(|check| check.on_fail() == OnFail::FollowUpTask && checks.contains(check.name()))
                .and_then(|check| check.follow_up().map(|file| (check.name().clone(), file.clone())))
        }) else {
            tracing::warn!(
                event = LogEvent::HistoryRecordIncomplete.as_str(),
                team = %source,
                "the rules of the repository no longer name the follow-up check of a failed acceptance; the notice that its follow-up started is not sent"
            );
            return None;
        };
        let lead = match self.lead_of(source) {
            Ok(lead) => lead,
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::HistoryRecordIncomplete.as_str(),
                    team = %source,
                    error = %error_chain(&error),
                    "the lead of a failed acceptance cannot be found; the notice that its follow-up started is not sent"
                );
                return None;
            }
        };
        let records = match self.parts.store.load_stage_records(&lead.task).await {
            Ok(records) => records,
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::HistoryRecordIncomplete.as_str(),
                    team = %source,
                    task = %lead.task,
                    error = %error_chain(&error),
                    "the stage records of a failed acceptance cannot be read; the notice that its follow-up started is not sent"
                );
                return None;
            }
        };
        let Some(outcome) = records
            .iter()
            .find(|record| {
                record.stage == StageName::BeforeTaskCloses
                    && record.commit == commit
                    && record.check == check
                    && record.outcome != StageCheckOutcome::Passed
            })
            .map(|record| record.outcome)
        else {
            tracing::warn!(
                event = LogEvent::HistoryRecordIncomplete.as_str(),
                team = %source,
                task = %lead.task,
                check = %check,
                "the failed record of a failed acceptance cannot be found; the notice that its follow-up started is not sent"
            );
            return None;
        };
        Some(FollowUpNotice {
            check,
            outcome,
            commit,
            file,
        })
    }

    /// Starts the follow-up team of the failed check `record` of `source`, reading the task list from `file`; when a
    /// follow-up already exists, accepts `source` by it instead, and when one is being started, does nothing.
    ///
    /// # Errors
    /// [`OwnerError`] when the start cannot be handed to the owner or the question cannot be asked.
    pub(super) async fn start_follow_up(
        &mut self,
        source: &TeamId,
        lead: &Lead,
        commit: &CommitId,
        failed: &[StageCheckRecord],
        record: &StageCheckRecord,
        file: &RulesFileName,
    ) -> Result<(), OwnerError> {
        let notice = FollowUpNotice {
            check: record.check.clone(),
            outcome: record.outcome,
            commit: commit.clone(),
            file: file.clone(),
        };
        if let Some(existing) = self.follow_up_team_of(source) {
            return self.accept_by_follow_up(source, &existing, Some(&notice)).await;
        }
        if !self.watch.follow_up_pending.insert(source.clone()) {
            return Ok(());
        }
        let request = match self.follow_up_request(source, commit, record, file).await {
            Ok(request) => request,
            Err(refusal) => {
                self.watch.follow_up_pending.remove(source);
                return self.ask_follow_up_refused(source, lead, commit, failed, &refusal).await;
            }
        };
        let (reply, answer) = oneshot::channel();
        let follow_up_of = FollowUpOf {
            source: source.clone(),
            commit: commit.clone(),
        };
        self.run_request_of(request, reply, Some(follow_up_of)).await?;
        let source_of_answer = source.clone();
        let commit_of_answer = commit.clone();
        let failed_of_answer = failed.to_vec();
        let notice_of_answer = notice;
        self.watch.follow_up_answers.spawn(async move {
            FollowUpAnswer {
                source: source_of_answer,
                commit: commit_of_answer,
                failed: failed_of_answer,
                notice: notice_of_answer,
                answer: answer.await,
            }
        });
        Ok(())
    }

    /// Records the answer of a follow-up start: accepts the source team when the follow-up started, and asks the human
    /// with the refusal when it did not.
    ///
    /// # Errors
    /// [`OwnerError`] when the acceptance cannot be recorded or the question cannot be asked.
    pub(in crate::daemon::owner) async fn follow_up_answer_done(
        &mut self,
        joined: Result<(tokio::task::Id, FollowUpAnswer), tokio::task::JoinError>,
    ) -> Result<(), OwnerError> {
        let (_, answer) = joined.map_err(OwnerError::StageAnswer)?;
        let FollowUpAnswer {
            source,
            commit,
            failed,
            notice,
            answer,
        } = answer;
        self.watch.follow_up_pending.remove(&source);
        let refusal = match answer {
            Ok(Ok(Reply::Started { team, .. })) => {
                return self.accept_by_follow_up(&source, &team, Some(&notice)).await;
            }
            Ok(Ok(other)) => format!("the follow-up team was not started: the daemon replied {other:?}"),
            Ok(Err(failure)) => failure.message,
            Err(error) => {
                tracing::warn!(
                    event = agent_core::log::LogEvent::TeamNotStarted.as_str(),
                    team = %source,
                    error = %error_chain(&error),
                    "the answer of a follow-up start was lost: no follow-up team is started for this failure"
                );
                return Ok(());
            }
        };
        let lead = self.lead_of(&source)?;
        self.ask_acceptance_question(&source, &lead, &commit, &failed, Some(&refusal))
            .await
    }

    /// Asks the human, in the lead's questions file, why the follow-up of `source` did not start.
    async fn ask_follow_up_refused(
        &mut self,
        source: &TeamId,
        lead: &Lead,
        commit: &CommitId,
        failed: &[StageCheckRecord],
        refusal: &str,
    ) -> Result<(), OwnerError> {
        self.ask_acceptance_question(source, lead, commit, failed, Some(refusal))
            .await
    }

    /// Accepts `source` as done by the follow-up team `follow`, and closes it as the checks would have; the notice
    /// that the follow-up started goes before the source team's done notice.
    async fn accept_by_follow_up(
        &mut self,
        source: &TeamId,
        follow: &TeamId,
        notice: Option<&FollowUpNotice>,
    ) -> Result<(), OwnerError> {
        let now = Timestamp::now(&self.parts.clock)?;
        if let Some(notice) = notice {
            self.tell_follow_up_started(source, follow, notice, now)?;
        }
        self.record_acceptance(
            source,
            Acceptance::Accepted {
                at: now,
                by: AcceptanceBy::FollowUp(follow.clone()),
            },
        );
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

    /// Tells the human that `follow` started to follow up the failed check `notice` names of `source`.
    fn tell_follow_up_started(
        &self,
        source: &TeamId,
        follow: &TeamId,
        notice: &FollowUpNotice,
        now: Timestamp,
    ) -> Result<(), OwnerError> {
        let lead = self.lead_of(source)?;
        let values = Variables::new()
            .with("team", follow.as_str())
            .and_then(|values| values.with("check", notice.check.as_str()))
            .and_then(|values| values.with("source", source.as_str()))
            .and_then(|values| values.with("stage", StageName::BeforeTaskCloses.as_str()))
            .and_then(|values| values.with("outcome", notice.outcome.as_str()))
            .and_then(|values| values.with("commit", notice.commit.as_str()))
            .and_then(|values| values.with("repo", lead.repo.as_str()))
            .and_then(|values| values.with("file", notice.file.as_str()));
        self.tell_human_notice(AutopilotNotice::FollowUpStarted, values, &lead, now, |v, c| {
            let text = self.parts.team_texts.render(TeamPrompt::NoticeFollowUpStarted, v)?;
            Ok(layout_notification(AutopilotNotice::FollowUpStarted.kind(), c, &text)?)
        });
        Ok(())
    }

    /// The start of a follow-up of `source`: its agents, its coordinator and its merge mode, with the task list of the
    /// file `file` and the last lines of the output of `record` quoted in its brief.
    ///
    /// # Errors
    /// The refusal text, which the question for the human shows, when a part of the start cannot be made.
    async fn follow_up_request(
        &self,
        source: &TeamId,
        commit: &CommitId,
        record: &StageCheckRecord,
        file: &RulesFileName,
    ) -> Result<RunRequest, String> {
        let Some(found) = self.parts.state.team(source) else {
            return Err(format!("team {source} is not in the state any more"));
        };
        let repo = found.repo().clone();
        let Some(checkout) = self.checkout_of_repo(&repo).await else {
            return Err(format!(
                "the repository {repo} has no checkout to start the follow-up from"
            ));
        };
        let path = self
            .parts
            .store
            .home()
            .rules_dir()
            .join(repo.as_str())
            .join(file.as_str());
        let text = tokio::fs::read_to_string(&path).await.map_err(|error| {
            format!(
                "cannot read the follow-up file {}: {}",
                path.display(),
                error_chain(&error)
            )
        })?;
        let output = read_log_tail(record.log.as_path()).await.map_err(|error| {
            format!(
                "cannot read the output of check {}: {}",
                record.check,
                error_chain(&error)
            )
        })?;
        let lines: Vec<&str> = output.lines().collect();
        let header = format!(
            "Follow-up of team {source}: check {} {} on {commit}. Its output:",
            record.check,
            record.outcome.as_str()
        );
        let list = agent_core::follow_up::task_list_with_output(&text, &header, &lines);
        let task_list = TaskListText::new(list)
            .map_err(|error| format!("the follow-up file {file} is not a task list: {}", error_chain(&error)))?;
        let names: Vec<agent_core::ids::AgentName> = found
            .crew()
            .roster()
            .into_iter()
            .filter(|(role, _)| matches!(role, Role::Solo | Role::Coordinator | Role::Member))
            .map(|(_, member)| member.agent().agent_name())
            .collect();
        let agents = AgentList::try_from(names).map_err(|error| {
            format!(
                "the agents of team {source} cannot start a follow-up: {}",
                error_chain(&error)
            )
        })?;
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
