//! The `[repo.stages] after_pr_merged` checks: queued on the gate service's stage lane right after a successful merge,
//! and the human told once for each failed or timed-out check.

use super::super::removal::checkout_of;
use super::{AutopilotNotice, Lead, Owner, OwnerError};
use crate::daemon::gate::{StageCheckJob, StageJob, StageNotQueued};
use crate::daemon::pr::publisher_of_pr;
use agent_core::config::{AbsolutePath, StageName};
use agent_core::history::{HistoryEvent, Record};
use agent_core::ids::{TaskId, TeamId};
use agent_core::log::LogEvent;
use agent_core::prompt::Variables;
use agent_core::protocol::{Failure, FailureKind};
use agent_core::state::{
    CommitId, Completion, ItemPhase, PrNumber, PullRequest, StageCheckOutcome, StageCheckRecord, Team, Timestamp,
};
use agent_runtime::{history::Reader, process::error_chain};
use std::collections::{HashMap, HashSet};
use tokio::sync::oneshot;
/// How long after a merge a daemon restart still re-queues the after-merge checks a restart cut.
const AFTER_MERGE_RECOVERY_WINDOW: time::Duration = time::Duration::hours(24);

/// How many of the newest first-parent commits of the base are scanned for a merge commit.
const MAX_MERGE_COMMIT_SCAN: usize = 200;

/// The pull requests of `team` merged inside the recovery window, each once.
fn merged_items_within_window(team: &Team, now: Timestamp) -> Vec<PullRequest> {
    let mut merged: Vec<PullRequest> = Vec::new();
    for item in team.items() {
        if let ItemPhase::Done {
            completion: Completion::Merged { pr, at },
        } = item.phase()
            && now.as_utc() - at.as_utc() <= AFTER_MERGE_RECOVERY_WINDOW
            && !merged.iter().any(|known| known.number == pr.number)
        {
            merged.push(pr.clone());
        }
    }
    merged
}

/// Logs a git failure of the merged item of `lead` with its operation.
fn warn_git(lead: &Lead, error: &dyn std::error::Error, operation: &str) {
    tracing::warn!(
        event = LogEvent::GitCallFailed.as_str(),
        repo = %lead.repo,
        task = %lead.task,
        operation,
        error = %error_chain(error),
        "a git call of a merged item failed"
    );
}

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
    /// Re-queues the repository's `after_pr_merged` checks for items merged in the last 24 hours whose records lack a
    /// result of one of them at the merge commit. A missing result is the trace of a stage job a restart cut.
    pub(in crate::daemon::owner) async fn recover_after_pr_merged_stages(&mut self) -> Result<(), OwnerError> {
        let now = Timestamp::now(&self.parts.clock)?;
        let teams: Vec<TeamId> = self.parts.state.teams().iter().map(|team| team.id().clone()).collect();
        for team_id in teams {
            let Some(team) = self.parts.state.team(&team_id).cloned() else {
                continue;
            };
            let Some(configured) = self.config_for_team(&team_id).repo(team.repo()) else {
                continue;
            };
            let check_names: Vec<String> = configured
                .stages()
                .checks(StageName::AfterPrMerged)
                .iter()
                .map(|check| check.name().as_str().to_owned())
                .collect();
            if check_names.is_empty() {
                continue;
            }
            let merged = merged_items_within_window(&team, now);
            if merged.is_empty() {
                continue;
            }
            let commits = self.merged_pull_commits(&team_id);
            let mut queued: HashSet<(TaskId, CommitId)> = HashSet::new();
            for pull in merged {
                let lead = match publisher_of_pr(&team, &pull)
                    .map_or_else(|| self.lead_of(&team_id), |task| self.publisher_of(&team_id, &task))
                {
                    Ok(lead) => lead,
                    Err(error) => {
                        tracing::warn!(event = LogEvent::HistoryRecordIncomplete.as_str(), team = %team_id, pr = %pull.number, error = %error_chain(&error), "the lead of a merged item cannot be found; its after-merge checks are skipped");
                        continue;
                    }
                };
                let commit = match commits.get(&pull.number).cloned() {
                    Some(commit) => Some(commit),
                    None => self.merge_commit_in_base(&lead, pull.number).await,
                };
                let Some(commit) = commit else {
                    tracing::warn!(event = LogEvent::GitCallFailed.as_str(), team = %team_id, task = %lead.task, pr = %pull.number, "no unambiguous merge commit is known for the merged pull request; its after-merge checks are skipped");
                    continue;
                };
                let records = match self.parts.store.load_stage_records(&lead.task).await {
                    Ok(records) => records,
                    Err(error) => {
                        tracing::warn!(event = LogEvent::HistoryRecordIncomplete.as_str(), team = %team_id, task = %lead.task, error = %error_chain(&error), "the stage records of a merged item cannot be read; its after-merge checks are skipped");
                        continue;
                    }
                };
                let missing = check_names.iter().any(|name| {
                    !records.iter().any(|record| {
                        record.stage == StageName::AfterPrMerged
                            && record.commit == commit
                            && record.check.as_str() == name.as_str()
                    })
                });
                if !missing || !queued.insert((lead.task.clone(), commit.clone())) {
                    continue;
                }
                self.start_after_pr_merged_stage(&team_id, &lead, pull.number, Some(&commit))
                    .await;
            }
        }
        Ok(())
    }

    /// The merge commit recorded by the history for each pull request of `team`.
    fn merged_pull_commits(&self, team: &TeamId) -> HashMap<PrNumber, CommitId> {
        let records =
            Reader::open(&self.parts.store.home().history_file()).and_then(|reader| reader.team_records(team));
        let records = match records {
            Ok(records) => records,
            Err(error) => {
                tracing::warn!(event = LogEvent::HistoryRecordIncomplete.as_str(), team = %team, error = %error, "the history of merged items cannot be read; their merge commits are looked for in the base branch");
                return HashMap::new();
            }
        };
        let mut commits = HashMap::new();
        for row in records {
            if let Record::Event(event) = row.record
                && let HistoryEvent::PullMerged {
                    pr,
                    commit: Some(commit),
                } = event.event
            {
                commits.insert(pr, commit);
            }
        }
        commits
    }

    /// Finds the merge commit of pull request `pr` on the base branch when the history has no `PullMerged` commit.
    /// Only a two-parent commit whose first line is GitHub's `Merge pull request #<pr> from <branch>` message counts.
    async fn merge_commit_in_base(&self, lead: &Lead, pr: PrNumber) -> Option<CommitId> {
        let base = self
            .base_branch(&lead.repo)
            .inspect_err(|error| warn_git(lead, error, "base branch"))
            .ok()?;
        let source = self.checkout_of_repo(&lead.repo).await?;
        let identity = agent_runtime::git::CommitIdentity::for_agent(self.parts.settings.config.git(), &lead.agent);
        let git = self.git_for_checkout(&source, identity);
        let tip = self
            .base_tip(&lead.repo, &git, &base)
            .await
            .inspect_err(|error| warn_git(lead, error, "base tip"))
            .ok()?;
        let line = git
            .first_parent_line(&tip)
            .await
            .inspect_err(|error| warn_git(lead, error, "base history"))
            .ok()?;
        let prefix = format!("Merge pull request #{pr} from ");
        let mut found: Option<CommitId> = None;
        for commit in line.into_iter().rev().take(MAX_MERGE_COMMIT_SCAN) {
            let metadata = git
                .read_commit_metadata(&commit)
                .await
                .inspect_err(|error| warn_git(lead, error, "base commit"))
                .ok()?;
            let merges = metadata.parents.len() >= 2
                && metadata
                    .message
                    .lines()
                    .next()
                    .is_some_and(|first| first.starts_with(&prefix));
            if !merges {
                continue;
            }
            if found.is_some() {
                tracing::warn!(event = LogEvent::GitCallFailed.as_str(), repo = %lead.repo, task = %lead.task, pr = %pr, "several commits on the base branch look like the merge commit of the pull request; its after-merge checks are skipped");
                return None;
            }
            found = Some(commit);
        }
        found
    }

    /// A repository checkout for the after-merge stage checks: the lead worktree's repository checkout when it is
    /// still there, or a surviving worktree or the recorded checkout of the repository after a restart.
    async fn after_merge_source(&self, team: &TeamId, lead: &Lead) -> Option<AbsolutePath> {
        if let Ok(git) = self.worktree_git(&lead.repo, &lead.task, &lead.agent) {
            match checkout_of(&git).await {
                Ok(checkout) => return Some(checkout),
                Err(error) => {
                    tracing::warn!(event = LogEvent::GitCallFailed.as_str(), team = %team, task = %lead.task, error = %error.message, "the after-merge stage checks cannot find the repository checkout of the lead worktree");
                }
            }
        }
        if let Some(checkout) = self.checkout_of_repo(&lead.repo).await {
            Some(checkout)
        } else {
            tracing::warn!(event = LogEvent::GitCallFailed.as_str(), team = %team, task = %lead.task, "the after-merge stage checks have no repository checkout left");
            None
        }
    }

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
        let Some(source) = self.after_merge_source(team, lead).await else {
            return;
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
        if records.iter().all(|record| record.outcome == StageCheckOutcome::Passed) {
            return Ok(());
        }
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
