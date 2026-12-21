//! Stage checks after a pull request is merged: the job queued for `after_pr_merged` and the notice of a failed check.

use agent_core::config::StageName;
use agent_core::ids::{TaskId, TeamId};
use agent_core::log::LogEvent;
use agent_core::prompt::Variables;
use agent_core::protocol::{Failure, FailureKind};
use agent_core::state::{CommitId, PrNumber, PullRequest, StageCheckOutcome, StageCheckRecord, Timestamp};
use tokio::sync::oneshot;

use super::{AutopilotNotice, Lead};
use crate::daemon::gate::{StageCheckJob, StageJob, StageNotQueued};
use crate::daemon::owner::removal::checkout_of;
use crate::daemon::owner::{Owner, OwnerError, StageAnswer};

impl Owner {
    /// Queues the repository's `after_pr_merged` checks on `commit` for `lead`, after its pull request merged.
    pub(super) async fn start_after_pr_merged(
        &mut self,
        team: &TeamId,
        lead: &Lead,
        pr: &PullRequest,
        commit: Option<&CommitId>,
    ) {
        let Some(commit) = commit else {
            tracing::warn!(
                event = LogEvent::GithubCallFailed.as_str(),
                team = %team,
                pr = %pr.number,
                "after_pr_merged checks skipped: GitHub reported no merge commit"
            );
            return;
        };
        let Some(repo) = self.config_for_team(team).repo(&lead.repo) else {
            return;
        };
        let checks = repo.stages().checks(StageName::AfterPrMerged);
        if checks.is_empty() {
            return;
        }
        let Some(queue) = self.gate.clone() else {
            tracing::warn!(
                event = LogEvent::RequestRefused.as_str(),
                team = %team,
                pr = %pr.number,
                "after_pr_merged checks were not queued: this daemon runs without a gate service"
            );
            return;
        };
        let Some(source) = self.after_pr_merged_source(team, lead, pr).await else {
            return;
        };
        let jobs: Vec<StageCheckJob> = checks
            .iter()
            .map(|check| StageCheckJob {
                name: check.name().clone(),
                run: check.run().clone(),
                timeout: check.timeout().as_duration(),
            })
            .collect();
        let (service_reply, completed) = oneshot::channel();
        let cancel = self.gate_cancel(&lead.task);
        let job = StageJob {
            task: lead.task.clone(),
            team: team.clone(),
            source,
            stage: StageName::AfterPrMerged,
            commit: commit.clone(),
            checks: jobs,
            cancel,
            reply: service_reply,
        };
        if let Err(not_queued) = queue.enqueue_stage(job) {
            let reason = match not_queued {
                StageNotQueued::Full => "the stage queue is full",
                StageNotQueued::Stopped => "the daemon is shutting down",
                StageNotQueued::Unavailable => "the daemon runs without a stage lane",
            };
            tracing::warn!(
                event = LogEvent::RequestRefused.as_str(),
                team = %team,
                pr = %pr.number,
                reason,
                "after_pr_merged checks were not queued"
            );
            return;
        }
        let (outcome_tx, outcome_rx) = oneshot::channel();
        let handle = self.gate_answers.spawn(async move {
            let result = match completed.await {
                Ok(result) => result,
                Err(error) => Err(Failure {
                    kind: FailureKind::Internal,
                    message: format!("the gate service ended without an answer: {error}"),
                }),
            };
            if outcome_tx.send(result).is_err() {
                tracing::debug!(
                    event = LogEvent::PeerGone.as_str(),
                    "the owner stopped waiting for an after_pr_merged answer"
                );
            }
        });
        self.shift_tracking.stage_answers.insert(
            handle.id(),
            StageAnswer {
                team: team.clone(),
                lead_task: lead.task.clone(),
                pr: pr.number,
                result: outcome_rx,
            },
        );
    }

    /// The repository checkout from which the after-merge verification checkout is made.
    async fn after_pr_merged_source(
        &self,
        team: &TeamId,
        lead: &Lead,
        pr: &PullRequest,
    ) -> Option<agent_core::config::AbsolutePath> {
        let git = match self.worktree_git(&lead.repo, &lead.task, &lead.agent) {
            Ok(git) => git,
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::GitCallFailed.as_str(),
                    team = %team,
                    pr = %pr.number,
                    error = %error,
                    "after_pr_merged checks were not queued: the repository checkout cannot be read"
                );
                return None;
            }
        };
        match checkout_of(&git).await {
            Ok(source) => Some(source),
            Err(failure) => {
                tracing::warn!(
                    event = LogEvent::GitCallFailed.as_str(),
                    team = %team,
                    pr = %pr.number,
                    error = %failure.message,
                    "after_pr_merged checks were not queued: the repository checkout cannot be read"
                );
                None
            }
        }
    }

    /// Handles the answer of an after-merge stage job: a failed or timed-out check tells the human, once.
    ///
    /// # Errors
    /// [`OwnerError`] when the clock cannot be read.
    pub(in crate::daemon::owner) fn stage_answer_done(&mut self, answer: StageAnswer) -> Result<(), OwnerError> {
        let StageAnswer {
            team,
            lead_task,
            pr,
            mut result,
        } = answer;
        match result.try_recv() {
            Ok(Ok(records)) => self.notify_stage_failures(&team, &lead_task, pr, &records)?,
            Ok(Err(failure)) if failure.kind == FailureKind::Conflict => {
                tracing::warn!(
                    event = LogEvent::RequestRefused.as_str(),
                    team = %team,
                    task = %lead_task,
                    error = %failure.message,
                    "a stage check was not run or not recorded"
                );
            }
            Ok(Err(failure)) => {
                tracing::error!(
                    event = LogEvent::GateCannotStart.as_str(),
                    team = %team,
                    task = %lead_task,
                    error = %failure.message,
                    "a stage check was not run or not recorded"
                );
            }
            Err(error) => tracing::debug!(
                event = LogEvent::PeerGone.as_str(),
                team = %team,
                task = %lead_task,
                error = %error,
                "a finished stage answer task delivered no result"
            ),
        }
        Ok(())
    }

    /// Tells the human about each failed or timed-out check in `records`.
    fn notify_stage_failures(
        &mut self,
        team: &TeamId,
        lead_task: &TaskId,
        pr: PrNumber,
        records: &[StageCheckRecord],
    ) -> Result<(), OwnerError> {
        let Some(pulls) = self.pulls.clone() else {
            return Ok(());
        };
        let lead = match self.publisher_of(team, lead_task) {
            Ok(lead) => lead,
            Err(error) => {
                tracing::error!(
                    event = LogEvent::NotificationFailed.as_str(),
                    team = %team,
                    task = %lead_task,
                    %error,
                    "an after_pr_merged notification has no task to be about"
                );
                return Ok(());
            }
        };
        let now = Timestamp::now(&self.parts.clock)?;
        for record in records
            .iter()
            .filter(|record| record.outcome != StageCheckOutcome::Passed)
        {
            let log = record.log.as_path().display().to_string();
            let values = Variables::new()
                .with("check", record.check.as_str())
                .and_then(|values| values.with("pr", pr.to_string()))
                .and_then(|values| values.with("team", team.as_str()))
                .and_then(|values| values.with("stage", record.stage.as_str()))
                .and_then(|values| values.with("commit", record.commit.as_str()))
                .and_then(|values| values.with("outcome", record.outcome.as_str()))
                .and_then(|values| values.with("log", log));
            self.tell_human(&pulls, AutopilotNotice::StageFailed, values, &lead, now);
        }
        Ok(())
    }
}
