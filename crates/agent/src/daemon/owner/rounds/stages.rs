//! The `[repo.stages] after_pr_merged` checks: queued on the gate service's stage lane right after a successful merge,
//! and the human told once for each failed or timed-out check.

use agent_core::config::StageName;
use agent_core::ids::{TaskId, TeamId};
use agent_core::log::LogEvent;
use agent_core::prompt::Variables;
use agent_core::protocol::{Failure, FailureKind};
use agent_core::state::{CommitId, PrNumber, StageCheckOutcome, StageCheckRecord, Timestamp};
use agent_runtime::process::error_chain;
use tokio::sync::oneshot;

use super::super::removal::checkout_of;
use super::{AutopilotNotice, Lead, Owner, OwnerError};
use crate::daemon::gate::{StageCheckJob, StageJob, StageNotQueued};

/// The result of one stage job, as its answer task returns it to the owner.
#[derive(Debug)]
pub(in crate::daemon::owner) struct StageAnswer {
    /// The task whose records and logs keep the results.
    task: TaskId,
    /// The task's team.
    team: TeamId,
    /// The pull request whose merge started the stage.
    pr: PrNumber,
    /// The finished checks, or the failure of the stage job.
    result: Result<Vec<StageCheckRecord>, Failure>,
}

impl Owner {
    /// Queues the repository's `after_pr_merged` checks on the merge commit `commit` for the lead task of `team`, when
    /// the rules file lists any. A failure to queue is logged and never undoes the merge.
    pub(super) async fn start_after_pr_merged_stage(
        &mut self,
        team: &TeamId,
        lead: &Lead,
        pr: PrNumber,
        commit: Option<&CommitId>,
    ) {
        let Some(configured) = self.config_for_team(team).repo(&lead.repo) else {
            return;
        };
        let checks = configured.stages().checks(StageName::AfterPrMerged);
        if checks.is_empty() {
            return;
        }
        let Some(commit) = commit else {
            tracing::warn!(
                event = LogEvent::GithubCallFailed.as_str(),
                team = %team,
                task = %lead.task,
                pr = %pr,
                "the after-merge stage checks are skipped: GitHub reported no merge commit"
            );
            return;
        };
        let Some(queue) = self.gate.clone() else {
            tracing::warn!(
                event = LogEvent::GateCannotStart.as_str(),
                team = %team,
                task = %lead.task,
                "the after-merge stage checks are not queued: this daemon runs without a gate service"
            );
            return;
        };
        let source = match self.worktree_git(&lead.repo, &lead.task, &lead.agent) {
            Ok(git) => match checkout_of(&git).await {
                Ok(checkout) => checkout,
                Err(error) => {
                    tracing::warn!(
                        event = LogEvent::GitCallFailed.as_str(),
                        team = %team,
                        task = %lead.task,
                        error = %error.message,
                        "the after-merge stage checks cannot find the repository checkout"
                    );
                    return;
                }
            },
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::GitCallFailed.as_str(),
                    team = %team,
                    task = %lead.task,
                    error = %error_chain(&error),
                    "the after-merge stage checks cannot read the lead worktree"
                );
                return;
            }
        };
        let checks = checks
            .iter()
            .map(|check| StageCheckJob {
                name: check.name().clone(),
                run: check.run().clone(),
                timeout: check.timeout().as_duration(),
            })
            .collect();
        let (reply, answer) = oneshot::channel();
        let job = StageJob {
            task: lead.task.clone(),
            team: team.clone(),
            source,
            stage: StageName::AfterPrMerged,
            commit: commit.clone(),
            checks,
            cancel: self.gate_cancel(&lead.task),
            reply,
        };
        if let Err(refused) = queue.enqueue_stage(job) {
            let reason = match refused {
                StageNotQueued::Full => "the stage queue is full",
                StageNotQueued::Stopped => "the daemon is shutting down",
                StageNotQueued::Unavailable => "the gate service has no stage lane",
            };
            tracing::warn!(
                event = LogEvent::GateCannotStart.as_str(),
                team = %team,
                task = %lead.task,
                reason,
                "the after-merge stage checks are not queued"
            );
            return;
        }
        let (task, team, pr) = (lead.task.clone(), team.clone(), pr);
        self.watch.stage_answers.spawn(async move {
            let result = match answer.await {
                Ok(result) => result,
                Err(error) => Err(Failure {
                    kind: FailureKind::Internal,
                    message: format!("the stage service ended without an answer: {error}"),
                }),
            };
            StageAnswer { task, team, pr, result }
        });
    }

    /// Tells the human once for each failed or timed-out check in `records`.
    pub(in crate::daemon::owner) fn notify_stage_failures(
        &mut self,
        team: &TeamId,
        task: &TaskId,
        pr: PrNumber,
        records: &[StageCheckRecord],
    ) -> Result<(), OwnerError> {
        let now = Timestamp::now(&self.parts.clock)?;
        let Some(pulls) = self.pulls.clone() else {
            tracing::warn!(
                event = LogEvent::NotificationFailed.as_str(),
                team = %team,
                task = %task,
                pr = %pr,
                "the human is not told of an after-merge stage failure: this daemon has no GitHub connection"
            );
            return Ok(());
        };
        let lead = match self.lead_of(team) {
            Ok(lead) => lead,
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::NotificationFailed.as_str(),
                    team = %team,
                    task = %task,
                    error = %error_chain(&error),
                    "the human cannot be told of an after-merge stage failure: the team has no lead"
                );
                return Ok(());
            }
        };
        for record in records {
            if record.outcome == StageCheckOutcome::Passed {
                continue;
            }
            let values = Variables::new()
                .with("check", record.check.as_str())
                .and_then(|values| values.with("pr", pr.to_string()))
                .and_then(|values| values.with("team", team.as_str()))
                .and_then(|values| values.with("stage", record.stage.as_str()))
                .and_then(|values| values.with("commit", record.commit.as_str()))
                .and_then(|values| values.with("outcome", record.outcome.as_str()))
                .and_then(|values| values.with("log", record.log.as_path().display().to_string()));
            self.tell_human(&pulls, AutopilotNotice::StageFailed, values, &lead, now);
        }
        Ok(())
    }

    /// Tells the human once for each failed or timed-out check of a finished stage job.
    pub(in crate::daemon::owner) fn stage_answer_done(
        &mut self,
        joined: Result<(tokio::task::Id, StageAnswer), tokio::task::JoinError>,
    ) -> Result<(), OwnerError> {
        let (_, answer) = joined.map_err(OwnerError::StageAnswer)?;
        let StageAnswer { task, team, pr, result } = answer;
        let records = match result {
            Ok(records) => records,
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::GateCannotStart.as_str(),
                    team = %team,
                    task = %task,
                    pr = %pr,
                    error = %error.message,
                    "an after-merge stage job did not finish"
                );
                return Ok(());
            }
        };
        self.notify_stage_failures(&team, &task, pr, &records)
    }
}
