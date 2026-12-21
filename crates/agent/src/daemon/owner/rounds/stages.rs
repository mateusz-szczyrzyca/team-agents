//! The `[repo.stages] after_pr_merged` checks: queued on the gate service's stage lane right after a successful merge,
//! and the human told once for each failed or timed-out check.

use std::collections::{HashMap, HashSet};

use agent_core::config::{AbsolutePath, StageName};
use agent_core::history::{HistoryEvent, Record};
use agent_core::ids::{BranchName, TaskId, TeamId};
use agent_core::log::LogEvent;
use agent_core::prompt::Variables;
use agent_core::protocol::{Failure, FailureKind};
use agent_core::state::{
    CommitId, Completion, ItemPhase, PrNumber, PullRequest, StageCheckOutcome, StageCheckRecord, Team, Timestamp,
};
use agent_runtime::history::Reader;
use agent_runtime::process::error_chain;
use tokio::sync::oneshot;

use super::super::removal::checkout_of;
use super::{AutopilotNotice, Lead, Owner, OwnerError};
use crate::daemon::gate::{StageCheckJob, StageJob, StageNotQueued};
use crate::daemon::pr::publisher_of_pr;

/// How long after a merge a daemon restart still re-queues the after-merge checks a restart cut.
const AFTER_MERGE_RECOVERY_WINDOW: time::Duration = time::Duration::hours(24);

/// What the history records about the pull requests of a team: their merge commit and their head branch.
#[derive(Debug, Default)]
struct MergedPullFacts {
    /// The merge commit recorded by `PullMerged`, by pull request.
    commits: HashMap<PrNumber, CommitId>,
    /// The head branch recorded by `PullOpened`, by pull request.
    branches: HashMap<PrNumber, BranchName>,
}

/// The items of `team` whose pull request merged inside the recovery window, each pull request once with its merge time.
fn merged_items_within_window(team: &Team, now: Timestamp) -> Vec<(PrNumber, Timestamp)> {
    let mut merged: Vec<(PrNumber, Timestamp)> = Vec::new();
    for item in team.items() {
        if let ItemPhase::Done {
            completion: Completion::Merged { pr, at },
        } = item.phase()
            && now.as_utc() - at.as_utc() <= AFTER_MERGE_RECOVERY_WINDOW
            && !merged.iter().any(|(known, _)| *known == pr.number)
        {
            merged.push((pr.number, *at));
        }
    }
    merged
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
            let facts = self.merged_pull_facts(&team_id);
            let mut queued: HashSet<(TaskId, CommitId)> = HashSet::new();
            for (pr, merged_at) in merged {
                let lead = self.merged_item_lead(&team_id, &team, pr, merged_at, &facts);
                let lead = match lead {
                    Ok(lead) => lead,
                    Err(error) => {
                        tracing::warn!(
                            event = LogEvent::HistoryRecordIncomplete.as_str(),
                            team = %team_id,
                            pr = %pr,
                            error = %error_chain(&error),
                            "the lead of a merged item cannot be found; its after-merge checks are skipped"
                        );
                        continue;
                    }
                };
                let commit = match facts.commits.get(&pr).cloned() {
                    Some(commit) => Some(commit),
                    None => self.merge_commit_in_base(&lead, pr).await,
                };
                let Some(commit) = commit else {
                    tracing::warn!(
                        event = LogEvent::GitCallFailed.as_str(),
                        team = %team_id,
                        task = %lead.task,
                        pr = %pr,
                        "no merge commit is known for the merged pull request; its after-merge checks are skipped"
                    );
                    continue;
                };
                let records = match self.parts.store.load_stage_records(&lead.task).await {
                    Ok(records) => records,
                    Err(error) => {
                        tracing::warn!(
                            event = LogEvent::HistoryRecordIncomplete.as_str(),
                            team = %team_id,
                            task = %lead.task,
                            error = %error_chain(&error),
                            "the stage records of a merged item cannot be read; its after-merge checks are skipped"
                        );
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
                self.start_after_pr_merged_stage(&team_id, &lead, pr, Some(&commit))
                    .await;
            }
        }
        Ok(())
    }

    /// The merge commit and head branch recorded by the history for each pull request of `team`.
    fn merged_pull_facts(&self, team: &TeamId) -> MergedPullFacts {
        let path = self.parts.store.home().history_file();
        let reader = match Reader::open(&path) {
            Ok(reader) => reader,
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::HistoryRecordIncomplete.as_str(),
                    team = %team,
                    error = %error,
                    "the history of merged items cannot be read; their merge commits are looked for in the base branch"
                );
                return MergedPullFacts::default();
            }
        };
        let records = match reader.team_records(team) {
            Ok(records) => records,
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::HistoryRecordIncomplete.as_str(),
                    team = %team,
                    error = %error,
                    "the history of merged items cannot be read; their merge commits are looked for in the base branch"
                );
                return MergedPullFacts::default();
            }
        };
        let mut facts = MergedPullFacts::default();
        for row in records {
            if let Record::Event(event) = row.record {
                match event.event {
                    HistoryEvent::PullOpened { number, branch, .. } => {
                        facts.branches.insert(number, branch);
                    }
                    HistoryEvent::PullMerged {
                        pr,
                        commit: Some(commit),
                    } => {
                        facts.commits.insert(pr, commit);
                    }
                    _ => {}
                }
            }
        }
        facts
    }

    /// The lead task whose worktree publishes pull request `pr` of `team`; the team lead when the history has no branch.
    fn merged_item_lead(
        &self,
        team_id: &TeamId,
        team: &Team,
        pr: PrNumber,
        merged_at: Timestamp,
        facts: &MergedPullFacts,
    ) -> Result<Lead, OwnerError> {
        let publisher = facts.branches.get(&pr).and_then(|branch| {
            let pull = PullRequest {
                number: pr,
                branch: branch.clone(),
                opened_at: merged_at,
            };
            publisher_of_pr(team, &pull)
        });
        match publisher {
            Some(task) => self.publisher_of(team_id, &task),
            None => self.lead_of(team_id),
        }
    }

    /// Finds the merge commit of pull request `pr` on the base branch when the history has no `PullMerged` commit.
    /// GitHub writes the pull request number in the merge commit message, so the base's first-parent line names it;
    /// this path runs only when the history was disabled or its merge record was lost.
    async fn merge_commit_in_base(&self, lead: &Lead, pr: PrNumber) -> Option<CommitId> {
        let base = match self.base_branch(&lead.repo) {
            Ok(base) => base,
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::GitCallFailed.as_str(),
                    repo = %lead.repo,
                    task = %lead.task,
                    error = %error_chain(&error),
                    "the base branch of a merged item cannot be read"
                );
                return None;
            }
        };
        let git = match self.worktree_git(&lead.repo, &lead.task, &lead.agent) {
            Ok(git) => git,
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::GitCallFailed.as_str(),
                    repo = %lead.repo,
                    task = %lead.task,
                    error = %error_chain(&error),
                    "the worktree of a merged item cannot be read"
                );
                return None;
            }
        };
        let tip = match self.base_tip(&lead.repo, &git, &base).await {
            Ok(tip) => tip,
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::GitCallFailed.as_str(),
                    repo = %lead.repo,
                    task = %lead.task,
                    error = %error_chain(&error),
                    "the base tip of a merged item cannot be read"
                );
                return None;
            }
        };
        let line = match git.first_parent_line(&tip).await {
            Ok(line) => line,
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::GitCallFailed.as_str(),
                    repo = %lead.repo,
                    task = %lead.task,
                    error = %error_chain(&error),
                    "the base history of a merged item cannot be read"
                );
                return None;
            }
        };
        let needle = format!("#{pr}");
        for commit in line.into_iter().rev() {
            let metadata = match git.read_commit_metadata(&commit).await {
                Ok(metadata) => metadata,
                Err(error) => {
                    tracing::warn!(
                        event = LogEvent::GitCallFailed.as_str(),
                        team = %lead.repo,
                        task = %lead.task,
                        error = %error_chain(&error),
                        "a commit of the base history cannot be read"
                    );
                    return None;
                }
            };
            if metadata.message.contains(&needle) {
                return Some(commit);
            }
        }
        None
    }

    /// A repository checkout for the after-merge stage checks: the lead worktree's repository checkout when it is
    /// still there, or a surviving worktree or the recorded checkout of the repository after a restart.
    async fn after_merge_source(&self, team: &TeamId, lead: &Lead) -> Option<AbsolutePath> {
        match self.worktree_git(&lead.repo, &lead.task, &lead.agent) {
            Ok(git) => match checkout_of(&git).await {
                Ok(checkout) => return Some(checkout),
                Err(error) => {
                    tracing::warn!(
                        event = LogEvent::GitCallFailed.as_str(),
                        team = %team,
                        task = %lead.task,
                        error = %error.message,
                        "the after-merge stage checks cannot find the repository checkout of the lead worktree"
                    );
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
            }
        }
        match self.checkout_of_repo(&lead.repo).await {
            Some(checkout) => Some(checkout),
            None => {
                tracing::warn!(
                    event = LogEvent::GitCallFailed.as_str(),
                    team = %team,
                    task = %lead.task,
                    "the after-merge stage checks have no repository checkout left"
                );
                None
            }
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
