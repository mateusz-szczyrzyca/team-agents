//! The follow-up team of a failed `follow_up_task` check: the check's file with the output quoted, and the source agents.
use agent_core::config::{RulesFileName, StageName};
use agent_core::ids::{AgentName, TeamId};
use agent_core::kinds::Role;
use agent_core::prompt::{TeamPrompt, Variables};
use agent_core::protocol::{AgentList, Failure, Reply, RunRequest};
use agent_core::state::{Acceptance, AcceptanceBy, StageCheckRecord, TaskListText, Timestamp};
use agent_runtime::process::error_chain;
use tokio::sync::oneshot;

use super::super::stage_output::read_log_tail;
use super::super::teams::{FollowUpOf, Look};
use super::{AutopilotNotice, Lead, Owner, OwnerError, layout_notification};
/// The answer of a follow-up start, as the task that awaits it returns it to the owner.
#[derive(Debug)]
pub(in crate::daemon::owner) struct FollowUpAnswer {
    /// The team whose failed acceptance asked for the follow-up.
    source: TeamId,
    /// The checks that failed, as the question for the human lists them when the start is refused.
    failed: Vec<StageCheckRecord>,
    /// The failed check that asked for the follow-up.
    record: StageCheckRecord,
    /// The file under `rules/<repo>/` that holds the follow-up task list.
    file: RulesFileName,
    /// The reply of the start, or the lost channel when the owner dropped the request before it answered.
    answer: Result<Result<Reply, Failure>, oneshot::error::RecvError>,
}

impl Owner {
    /// The follow-up team that `source` started, if the state holds one.
    fn follow_up_team_of(&self, source: &TeamId) -> Option<TeamId> {
        let teams = self.parts.state.teams();
        teams
            .iter()
            .find_map(|team| (team.follow_up_of() == Some(source)).then(|| team.id().clone()))
    }
    /// Accepts every source team whose follow-up the state holds and whose acceptance was not yet recorded.
    ///
    /// # Errors
    /// [`OwnerError`] when the acceptance cannot be recorded or the source team cannot be closed.
    pub(in crate::daemon::owner) async fn recover_follow_ups(&mut self) -> Result<(), OwnerError> {
        let mut pending = Vec::new();
        for follow in self.parts.state.teams() {
            let Some(source) = follow.follow_up_of() else { continue };
            let acceptance = self.parts.state.team(source).and_then(|t| t.acceptance());
            if matches!(acceptance, Some(Acceptance::Failed { .. })) {
                pending.push((source.clone(), follow.id().clone()));
            }
        }
        for (source, follow) in pending {
            self.accept_by_follow_up(&source, &follow, None).await?;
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
                    .ask_acceptance_question(source, lead, &record.commit, failed, Some(&refusal))
                    .await;
            }
        };
        let (reply, answer) = oneshot::channel();
        let follow_up_of = FollowUpOf {
            source: source.clone(),
            commit: record.commit.clone(),
        };
        self.run_request_of(request, reply, Some(follow_up_of)).await?;
        let (source, failed, record, file) = (source.clone(), failed.to_vec(), record.clone(), file.clone());
        self.watch.follow_up_answers.spawn(async move {
            FollowUpAnswer {
                source,
                failed,
                record,
                file,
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
        self.watch.follow_up_pending.remove(&found.source);
        let refusal = match found.answer {
            Ok(Ok(Reply::Started { team, .. })) => {
                return self
                    .accept_by_follow_up(&found.source, &team, Some((&found.record, &found.file)))
                    .await;
            }
            Ok(Ok(other)) => format!("the follow-up team was not started: the daemon replied {other:?}"),
            Ok(Err(failure)) => failure.message,
            Err(error) => {
                tracing::warn!(
                    event = agent_core::log::LogEvent::TeamNotStarted.as_str(),
                    team = %found.source,
                    error = %error_chain(&error),
                    "the answer of a follow-up start was lost"
                );
                return Ok(());
            }
        };
        let lead = self.lead_of(&found.source)?;
        let (source, commit, failed) = (&found.source, &found.record.commit, &found.failed);
        self.ask_acceptance_question(source, &lead, commit, failed, Some(&refusal))
            .await
    }
    /// Accepts `source` by `follow`, notices the start first when given, then closes it as the checks would have.
    async fn accept_by_follow_up(
        &mut self,
        source: &TeamId,
        follow: &TeamId,
        notice: Option<(&StageCheckRecord, &RulesFileName)>,
    ) -> Result<(), OwnerError> {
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
            .and_then(|values| values.with("check", record.check.as_str()))
            .and_then(|values| values.with("source", source.as_str()))
            .and_then(|values| values.with("stage", StageName::BeforeTaskCloses.as_str()))
            .and_then(|values| values.with("outcome", record.outcome.as_str()))
            .and_then(|values| values.with("commit", record.commit.as_str()))
            .and_then(|values| values.with("repo", lead.repo.as_str()))
            .and_then(|values| values.with("file", file.as_str()));
        self.tell_human_notice(AutopilotNotice::FollowUpStarted, values, &lead, now, |v, c| {
            let text = self.parts.team_texts.render(TeamPrompt::NoticeFollowUpStarted, v)?;
            Ok(layout_notification(AutopilotNotice::FollowUpStarted.kind(), c, &text)?)
        });
        Ok(())
    }
    /// The start of a follow-up of `source` from `record` and `file`.
    ///
    /// # Errors
    /// The refusal text for the question, when a part of the start cannot be made.
    async fn follow_up_request(
        &self,
        source: &TeamId,
        record: &StageCheckRecord,
        file: &RulesFileName,
    ) -> Result<RunRequest, String> {
        let found = self.parts.state.team(source);
        let found = found.ok_or_else(|| format!("team {source} is gone"))?;
        let repo = found.repo().clone();
        let checkout = self.checkout_of_repo(&repo).await;
        let checkout = checkout.ok_or_else(|| format!("repository {repo} has no checkout"))?;
        let rules = self.parts.store.home().rules_dir();
        let path = rules.join(repo.as_str()).join(file.as_str());
        let text = tokio::fs::read_to_string(&path).await;
        let text = text.map_err(|error| format!("cannot read {}: {}", path.display(), error_chain(&error)))?;
        let output = read_log_tail(record.log.as_path()).await;
        let output = output.map_err(|error| format!("cannot read check {}: {}", record.check, error_chain(&error)))?;
        let lines: Vec<&str> = output.lines().collect();
        let (check, outcome, commit) = (record.check.as_str(), record.outcome.as_str(), record.commit.as_str());
        let header = format!("Follow-up of team {source}: check {check} {outcome} on {commit}. Its output:");
        let list = agent_core::follow_up::task_list_with_output(&text, &header, &lines);
        let task_list =
            TaskListText::new(list).map_err(|error| format!("follow-up file {file}: {}", error_chain(&error)))?;
        let mut names: Vec<AgentName> = Vec::new();
        for (role, member) in found.crew().roster() {
            if matches!(role, Role::Solo | Role::Coordinator | Role::Member) {
                names.push(member.agent().agent_name());
            }
        }
        let agents =
            AgentList::try_from(names).map_err(|error| format!("agents of team {source}: {}", error_chain(&error)))?;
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
