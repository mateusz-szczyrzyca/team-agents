//! The follow-up team of a failed `follow_up_task` check: its task list is the file the check names, with the check's
//! output quoted in its brief, and the agents of the team whose acceptance failed, accepted once it starts.

use agent_core::config::{RulesFileName, StageName};
use agent_core::ids::TeamId;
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
        let pending: Vec<_> = self
            .parts
            .state
            .teams()
            .iter()
            .filter_map(|team| {
                let source = team.follow_up_of()?;
                let found = self.parts.state.team(source)?;
                matches!(found.acceptance(), Some(Acceptance::Failed { .. }))
                    .then(|| (source.clone(), team.id().clone()))
            })
            .collect();
        for (source, follow) in pending {
            self.accept_by_follow_up(&source, &follow, None).await?;
        }
        Ok(())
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
        let (source_of_answer, failed_of_answer) = (source.clone(), failed.to_vec());
        let (record_of_answer, file_of_answer) = (record.clone(), file.clone());
        self.watch.follow_up_answers.spawn(async move {
            FollowUpAnswer {
                source: source_of_answer,
                failed: failed_of_answer,
                record: record_of_answer,
                file: file_of_answer,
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
            failed,
            record,
            file,
            answer,
        } = answer;
        self.watch.follow_up_pending.remove(&source);
        let refusal = match answer {
            Ok(Ok(Reply::Started { team, .. })) => {
                return self.accept_by_follow_up(&source, &team, Some((&record, &file))).await;
            }
            Ok(Ok(other)) => format!("the follow-up team was not started: the daemon replied {other:?}"),
            Ok(Err(failure)) => failure.message,
            Err(error) => {
                tracing::warn!(
                    event = agent_core::log::LogEvent::TeamNotStarted.as_str(),
                    team = %source,
                    error = %error_chain(&error),
                    "the answer of a follow-up start was lost"
                );
                return Ok(());
            }
        };
        let lead = self.lead_of(&source)?;
        self.ask_acceptance_question(&source, &lead, &record.commit, &failed, Some(&refusal))
            .await
    }

    /// Accepts `source` as done by the follow-up team `follow`, and closes it as the checks would have; the notice
    /// that the follow-up started goes before the source team's done notice.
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

    /// The start of a follow-up of `source`: its agents, its coordinator and its merge mode, with the task list of the
    /// file `file` and the last lines of the output of `record` quoted in its brief.
    ///
    /// # Errors
    /// The refusal text, which the question for the human shows, when a part of the start cannot be made.
    async fn follow_up_request(
        &self,
        source: &TeamId,
        record: &StageCheckRecord,
        file: &RulesFileName,
    ) -> Result<RunRequest, String> {
        let found = self
            .parts
            .state
            .team(source)
            .ok_or_else(|| format!("team {source} is gone"))?;
        let repo = found.repo().clone();
        let checkout = self
            .checkout_of_repo(&repo)
            .await
            .ok_or_else(|| format!("repository {repo} has no checkout"))?;
        let rules = self.parts.store.home().rules_dir();
        let path = rules.join(repo.as_str()).join(file.as_str());
        let text = tokio::fs::read_to_string(&path)
            .await
            .map_err(|error| format!("cannot read {}: {}", path.display(), error_chain(&error)))?;
        let output = read_log_tail(record.log.as_path())
            .await
            .map_err(|error| format!("cannot read check {}: {}", record.check, error_chain(&error)))?;
        let lines: Vec<&str> = output.lines().collect();
        let (check, outcome, commit) = (record.check.as_str(), record.outcome.as_str(), record.commit.as_str());
        let header = format!("Follow-up of team {source}: check {check} {outcome} on {commit}. Its output:");
        let list = agent_core::follow_up::task_list_with_output(&text, &header, &lines);
        let task_list =
            TaskListText::new(list).map_err(|error| format!("follow-up file {file}: {}", error_chain(&error)))?;
        let names: Vec<agent_core::ids::AgentName> = found
            .crew()
            .roster()
            .into_iter()
            .filter(|(role, _)| matches!(role, Role::Solo | Role::Coordinator | Role::Member))
            .map(|(_, member)| member.agent().agent_name())
            .collect();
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
