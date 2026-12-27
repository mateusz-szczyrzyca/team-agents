//! The `[repo.stages]` checks around a pull request: `after_pr_published` on each tip pushed to it, whose results the
//! merge reads, and `after_pr_merged` queued on the gate service's stage lane right after a successful merge, when the
//! human is told once for each failed or timed-out check.

use super::super::removal::checkout_of;
use super::super::stage_output::read_log_tail;
use super::after_merge_question::asks_human;
use super::follow_up::FollowUpList;
use super::publish::Site;
use super::stages_agent::StageRun;
use super::{AutopilotNotice, Lead, Owner, OwnerError, PendingStageObservation, Pulls, layout_notification};
use crate::daemon::gate::{RunAgain, StageCheckJob, StageJob, StageNotQueued, append_note, open_observation_log};
use crate::daemon::merge::count;
use crate::daemon::owner::teams::Look;
use crate::daemon::pr::publisher_of_pr;
use agent_core::config::{AbsolutePath, CheckName, Minutes, OnFail, RepoName, StageCheck, StageName};
use agent_core::decide::round::RoundPolicy;
use agent_core::history::{HistoryEvent, Record};
use agent_core::ids::{ItemId, RoundId, TaskId, TeamId};
use agent_core::log::LogEvent;
use agent_core::prompt::{AutopilotPrompt, TeamPrompt, Variables};
use agent_core::protocol::{EventKind, Failure, FailureKind};
use agent_core::review_findings::{Finding, Report, Severity};
use agent_core::state::{
    Acceptance, AcceptanceBy, CommitId, Completion, ItemPhase, PrNumber, PullRequest, Review, ReviewOutcome,
    StageCheckOutcome, StageCheckRecord, StageCheckResult, StageObservation, StageQuestionState, Team, Timestamp,
};
use agent_core::status::{ItemStatus, ReviewVerdict};
use agent_runtime::history::Reader;
use agent_runtime::process::error_chain;
use std::collections::{HashMap, HashSet};
use std::num::NonZeroU32;
use std::time::Duration;
use tokio::sync::oneshot;

/// A result of an acceptance operation.
type OwnerResult<T> = Result<T, OwnerError>;

/// How long after a merge a daemon restart still re-queues the after-merge checks a restart cut.
const AFTER_MERGE_RECOVERY_WINDOW: time::Duration = time::Duration::hours(24);

/// How many of the newest first-parent commits of the base are scanned for a merge commit.
const MAX_MERGE_COMMIT_SCAN: usize = 200;

/// The pull requests of `team` merged inside the recovery window, each once.
fn merged_items_within_window(team: &Team, now: Timestamp) -> Vec<PullRequest> {
    let mut merged: Vec<PullRequest> = Vec::new();
    for item in team.items() {
        if let ItemPhase::Done {
            completion: Completion::Merged { pr, at, .. },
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

/// Whether a stage record already settles `entry`: a passed record always does, and any record finished after the
/// entry started belongs to the observation that produced it. An entry started after a failed or timed-out record is a
/// fresh rerun.
fn observation_is_settled(entry: &StageObservation, records: &[StageCheckRecord]) -> bool {
    records
        .iter()
        .find(|record| record.stage == entry.stage && record.commit == entry.commit && record.check == entry.check)
        .is_some_and(|record| record.outcome == StageCheckOutcome::Passed || entry.started_at < record.finished_at)
}

/// The result of one stage job, as its answer task returns it to the owner.
#[derive(Debug)]
pub(in crate::daemon::owner) struct StageAnswer {
    /// The task whose records and logs keep the results.
    task: TaskId,
    /// The task's team.
    team: TeamId,
    /// The pull request whose publication or merge started the stage; none for an acceptance stage.
    pr: Option<PrNumber>,
    /// The stage whose checks ran.
    stage: StageName,
    /// The commit the checks judged.
    commit: CommitId,
    /// The finished checks, or the failure of the stage job.
    result: Result<Vec<StageCheckRecord>, Failure>,
}

/// What came of sending an approved item back to fix a failed stage check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StageSendBack {
    /// The item went back to its team as a new fix pass.
    Started,
    /// The item cannot go back to fix: its fix passes are spent. The human is asked then.
    Limit,
    /// No member of the team can take the fix pass. The merge waits, and the human is not asked.
    NoMember,
}

/// What an integration team merges: GitHub's head, or the approved tip its `before_pr_merged` checks passed on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum IntegrationReady {
    /// The checks are not ready at this look: the merge waits for them.
    Waits,
    /// The team has no `before_pr_merged` checks: GitHub's head is merged, as before the checks existed.
    Unchecked,
    /// The checks passed at this approved tip, which is the head the merge is asked for.
    Checked(CommitId),
}

/// The error of a team that is not in the state.
fn lost_team(team: &TeamId) -> OwnerError {
    OwnerError::LostTeam { team: team.clone() }
}

/// The error of an item that is not in its team.
fn lost_item(team: &TeamId, item: ItemId) -> OwnerError {
    OwnerError::LostItem {
        team: team.clone(),
        item,
    }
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
                    Some(commit) => {
                        if !self.ensure_commit_available(&lead, &commit).await {
                            continue;
                        }
                        Some(commit)
                    }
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
                if missing {
                    // A question is asked only once every check of the commit has its record: a question asked
                    // while a check still runs would lack that check's failure.
                    if queued.insert((lead.task.clone(), commit.clone())) {
                        self.start_stage(&team_id, &lead, pull.number, StageName::AfterPrMerged, Some(&commit))
                            .await;
                    }
                    continue;
                }
                Box::pin(self.start_after_merge_follow_ups(&team_id, &lead.task, pull.number, &commit, &records))
                    .await?;
                self.reconcile_after_merge_failures(&team_id, &lead.task, pull.number, &commit, &records)
                    .await?;
            }
        }
        Ok(())
    }

    /// Whether `team` is accepted or closed, so its pending observations are no longer retried.
    fn team_accepted(&self, team: &TeamId) -> bool {
        self.closed.contains(team)
            || self
                .parts
                .state
                .team(team)
                .and_then(Team::acceptance)
                .is_some_and(|acceptance| matches!(acceptance, Acceptance::Accepted { .. }))
    }

    /// Loads the stage records of `task` for observation recovery; `None` when they cannot be read, after logging.
    async fn recovery_stage_records(&self, team: &TeamId, task: &TaskId) -> Option<Vec<StageCheckRecord>> {
        match self.parts.store.load_stage_records(task).await {
            Ok(records) => Some(records),
            Err(error) => {
                tracing::warn!(event = LogEvent::HistoryRecordIncomplete.as_str(), team = %team, task = %task, error = %error_chain(&error), "the stage records of a task cannot be read; its observations are not recovered");
                None
            }
        }
    }

    /// Recovers the running observation checks kept in `records/<task>/observations.json`: a check past its deadline
    /// records `timed_out` once and settles its stage, and one still running resumes from its stored start time. This
    /// runs regardless of the after-merge recovery window, so an observation that outlives it still settles.
    pub(in crate::daemon::owner) async fn recover_stage_observations(&mut self) -> Result<(), OwnerError> {
        let now = Timestamp::now(&self.parts.clock)?;
        let mut tasks: Vec<(TeamId, TaskId)> = Vec::new();
        for team in self.parts.state.teams() {
            let team_id = team.id().clone();
            for (_, member) in team.crew().roster() {
                let task = member.task().clone();
                if !tasks.iter().any(|(_, known)| known == &task) {
                    tasks.push((team_id.clone(), task));
                }
            }
        }
        for (team, task) in tasks {
            let observations = match self.parts.store.load_observations(&task).await {
                Ok(observations) => observations,
                Err(error) => {
                    tracing::warn!(event = LogEvent::HistoryRecordIncomplete.as_str(), team = %team, task = %task, error = %error_chain(&error), "the observations of a task cannot be read; they are not recovered");
                    continue;
                }
            };
            if observations.is_empty() {
                continue;
            }
            let Some(records) = self.recovery_stage_records(&team, &task).await else {
                continue;
            };
            let Some(repo) = self.parts.state.team(&team).map(|found| found.repo().clone()) else {
                continue;
            };
            let accepted = self.team_accepted(&team);
            let mut remaining = Vec::with_capacity(observations.len());
            let mut changed = false;
            let mut timed_out: Vec<(StageName, CommitId)> = Vec::new();
            for entry in observations {
                let Some(check) = self
                    .stage_checks(&team, &repo, entry.stage)
                    .into_iter()
                    .find(|check| check.name() == &entry.check)
                else {
                    changed = true;
                    continue;
                };
                let Some(observe_minutes) = check.observe_minutes() else {
                    changed = true;
                    continue;
                };
                if accepted && entry.stage == StageName::BeforeTaskCloses {
                    self.watch.stage_observations.remove(&(
                        task.clone(),
                        entry.stage,
                        entry.commit.clone(),
                        entry.check.clone(),
                    ));
                    changed = true;
                    continue;
                }
                if observation_is_settled(&entry, &records) {
                    changed = true;
                    continue;
                }
                let seconds = i64::from(observe_minutes.whole_minutes()).saturating_mul(60);
                let deadline = Timestamp::from_utc(entry.started_at.as_utc() + time::Duration::seconds(seconds))?;
                if now >= deadline {
                    self.time_out_observation(&team, &task, entry.stage, &entry.check, &entry.commit, observe_minutes)
                        .await?;
                    timed_out.push((entry.stage, entry.commit.clone()));
                    changed = true;
                    continue;
                }
                let pr = if entry.stage == StageName::AfterPrMerged {
                    self.merged_pr_of_commit(&team, &entry.commit)
                } else {
                    None
                };
                self.watch.stage_observations.insert(
                    (task.clone(), entry.stage, entry.commit.clone(), entry.check.clone()),
                    PendingStageObservation {
                        team: team.clone(),
                        pr,
                        next_try: now,
                    },
                );
                remaining.push(entry);
            }
            if changed {
                self.parts.store.save_observations(&task, &remaining).await?;
            }
            for (stage, commit) in timed_out {
                let pr = if stage == StageName::AfterPrMerged {
                    self.merged_pr_of_commit(&team, &commit)
                } else {
                    None
                };
                Box::pin(self.maybe_finish_stage(&team, &task, pr, stage, &commit)).await?;
            }
        }
        Ok(())
    }

    /// The pull request whose merge commit is `commit` in `team`, from the history's merged records.
    fn merged_pr_of_commit(&self, team: &TeamId, commit: &CommitId) -> Option<PrNumber> {
        self.merged_pull_commits(team)
            .into_iter()
            .find_map(|(pr, merged)| (merged == *commit).then_some(pr))
    }

    /// Makes `commit` available in the repository checkout of `lead`, fetching it from origin when only the remote has
    /// the object.
    async fn ensure_commit_available(&self, lead: &Lead, commit: &CommitId) -> bool {
        let Some(source) = self.checkout_of_repo(&lead.repo).await else {
            tracing::warn!(event = LogEvent::GitCallFailed.as_str(), repo = %lead.repo, task = %lead.task, commit = %commit, "the merge commit of the pull request cannot be fetched: no repository checkout is known");
            return false;
        };
        let identity = agent_runtime::git::CommitIdentity::for_agent(self.parts.settings.config.git(), &lead.agent);
        let git = self.git_for_checkout(&source, identity);
        match git.resolve_commit(commit.as_str()).await {
            Ok(Some(_)) => true,
            Ok(None) => match git.fetch_commit(commit).await {
                Ok(()) => true,
                Err(error) => {
                    warn_git(lead, &error, "fetch merge commit");
                    false
                }
            },
            Err(error) => {
                warn_git(lead, &error, "resolve merge commit");
                false
            }
        }
    }

    /// The merge commit recorded by the team's durable receipts or the history for each pull request of `team`.
    ///
    /// A receipt's commit must differ from its merged head: a receipt that reports the head itself adds no merge
    /// commit of its own, so legacy history and two-parent fallbacks still decide that case.
    fn merged_pull_commits(&self, team: &TeamId) -> HashMap<PrNumber, CommitId> {
        let mut commits = HashMap::new();
        let records =
            Reader::open(&self.parts.store.home().history_file()).and_then(|reader| reader.team_records(team));
        match records {
            Ok(records) => {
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
            }
            Err(error) => {
                tracing::warn!(event = LogEvent::HistoryRecordIncomplete.as_str(), team = %team, error = %error, "the history of merged items cannot be read; their merge commits are looked for in the base branch");
            }
        }
        if let Some(found) = self.parts.state.team(team) {
            let receipts = found
                .rounds()
                .iter()
                .filter_map(|round| round.merge_receipt().cloned())
                .chain(found.items().iter().filter_map(|item| item.phase().merge_receipt()));
            for receipt in receipts {
                if let Some(commit) = receipt.commit
                    && commit != receipt.head
                {
                    commits.insert(receipt.pr.number, commit);
                }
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

    /// Origin's base commit read from the repository checkout of `lead`.
    pub(in crate::daemon::owner) async fn acceptance_base_tip(&self, lead: &Lead) -> Option<CommitId> {
        let repo = &lead.repo;
        let base = self.base_branch(repo);
        let base = base.inspect_err(|e| warn_git(lead, e, "base branch")).ok()?;
        let source = self.checkout_of_repo(repo).await?;
        let identity = agent_runtime::git::CommitIdentity::for_agent(self.parts.settings.config.git(), &lead.agent);
        let git = self.git_for_checkout(&source, identity);
        let tip = self.base_tip(repo, &git, &base).await;
        tip.inspect_err(|e| warn_git(lead, e, "base tip")).ok()
    }

    /// When a failed acceptance is polled again: `now` plus the repository's `retry_minutes`.
    fn acceptance_next_look(&self, repo: &RepoName, now: Timestamp) -> OwnerResult<Timestamp> {
        let configured = self.parts.settings.config_for(repo).repo(repo);
        let retry = configured.map_or(Duration::from_secs(600), |f| f.stages().retry().as_duration());
        let seconds = i64::try_from(retry.as_secs()).unwrap_or(i64::MAX);
        Ok(Timestamp::from_utc(now.as_utc() + time::Duration::seconds(seconds))?)
    }

    /// Records `acceptance` on `team`.
    pub(in crate::daemon::owner) fn record_acceptance(&mut self, team: &TeamId, acceptance: Acceptance) {
        if let Some(mut found) = self.parts.state.team_mut(team) {
            found.record_acceptance(acceptance);
        }
    }

    /// Advances the failed acceptance of `team` on `commit` to `next_look`.
    fn advance_acceptance(&mut self, team: &TeamId, commit: &CommitId, next_look: Timestamp) -> bool {
        let found = self.parts.state.team_mut(team);
        found.is_some_and(|mut found| found.advance_acceptance(commit, next_look))
    }

    /// Returns the acceptance of `team` to `pending` and looks at the team later.
    async fn defer_acceptance(&mut self, team: &TeamId) -> OwnerResult<()> {
        self.record_acceptance(team, Acceptance::Pending);
        self.look_at(team);
        self.save().await
    }

    /// The checks of `stage` for `team`: the rules file's checks, and in `before_task_closes` also the checks of the
    /// team's task list `## Acceptance` section.
    pub(super) fn stage_checks(&self, team: &TeamId, repo: &RepoName, stage: StageName) -> Vec<StageCheck> {
        let mut checks = self
            .config_for_team(team)
            .repo(repo)
            .map_or_else(Vec::new, |configured| configured.stages().checks(stage).to_vec());
        if stage == StageName::BeforeTaskCloses
            && let Some(found) = self.parts.state.team(team)
        {
            checks.extend(found.task_list().list().acceptance().iter().cloned());
        }
        checks
    }

    /// The `before_task_closes` checks of `team`: the rules file's checks, then the checks of the team's task list
    /// `## Acceptance` section.
    pub(super) fn closing_checks(&self, team: &TeamId, repo: &RepoName) -> Vec<StageCheck> {
        self.stage_checks(team, repo, StageName::BeforeTaskCloses)
    }

    /// Starts the acceptance checks of a finished team on origin's base tip, or polls a failed one.
    pub(in crate::daemon::owner) async fn look_acceptance(
        &mut self,
        team: &TeamId,
        look: &mut Look,
    ) -> OwnerResult<()> {
        let lead = self.lead_of(team)?;
        let acceptance = self.parts.state.team(team).and_then(Team::acceptance).cloned();
        if self.retry_acceptance_question(team).await? {
            return Ok(());
        }
        let now = Timestamp::now(&self.parts.clock)?;
        let closing = self.closing_checks(team, &lead.repo);
        if acceptance.is_some() && closing.is_empty() {
            let accepted = Acceptance::Accepted {
                at: now,
                by: AcceptanceBy::Checks,
            };
            self.record_acceptance(team, accepted);
            look.changed = true;
            Box::pin(self.close_if_finished(team, look)).await?;
            return Ok(());
        }
        if self.watch.acceptance_retry.get(team).is_some_and(|retry| now < *retry) {
            return Ok(());
        }
        let Some(commit) = self.acceptance_base_tip(&lead).await else {
            let retry = self.acceptance_next_look(&lead.repo, now)?;
            if let Some(Acceptance::Failed { commit: failed, .. }) = &acceptance {
                look.changed |= self.advance_acceptance(team, failed, retry);
            } else if matches!(&acceptance, Some(Acceptance::Pending)) {
                self.watch.acceptance_retry.insert(team.clone(), retry);
            }
            return Ok(());
        };
        self.watch.acceptance_retry.remove(team);
        if matches!(&acceptance, Some(Acceptance::Failed { .. })) {
            let retry = self.acceptance_next_look(&lead.repo, now)?;
            if self.advance_acceptance(team, &commit, retry) {
                look.changed = true;
                return Ok(());
            }
        }
        if self.start_acceptance_stage(team, &lead, &commit).await? {
            self.record_acceptance(
                team,
                Acceptance::Checking {
                    commit: commit.clone(),
                    since: now,
                },
            );
            look.changed = true;
            tracing::info!(event = LogEvent::TeamChanged.as_str(), team = %team, change = "accepting", "a finished team is accepting: its before_task_closes checks run on the base branch");
            // An agent check without a pool worker records its verdict at once: the acceptance settles here. Boxed
            // because settling it may close the team, which looks at the acceptance again.
            Box::pin(self.maybe_finish_stage(team, &lead.task, None, StageName::BeforeTaskCloses, &commit)).await?;
        }
        Ok(())
    }

    /// Re-queues the `before_task_closes` checks of every team whose acceptance was checking when the daemon stopped.
    pub(in crate::daemon::owner) async fn recover_acceptance(&mut self) -> OwnerResult<()> {
        let mut checking = Vec::new();
        for team in self.parts.state.teams() {
            if let Some(Acceptance::Checking { commit, .. }) = team.acceptance() {
                checking.push((team.id().clone(), commit.clone()));
            }
        }
        for (team, commit) in checking {
            match self.lead_of(&team) {
                Ok(lead) => {
                    self.start_acceptance_stage(&team, &lead, &commit).await?;
                    // An agent check recorded before the restart settles the acceptance here. Boxed to keep the
                    // recovery's future compact.
                    Box::pin(self.maybe_finish_stage(&team, &lead.task, None, StageName::BeforeTaskCloses, &commit))
                        .await?;
                }
                Err(error) => {
                    tracing::warn!(event = LogEvent::HistoryRecordIncomplete.as_str(), team = %team, error = %error_chain(&error), "the lead of a checking team cannot be found; its acceptance checks are skipped");
                    self.defer_acceptance(&team).await?;
                }
            }
        }
        Ok(())
    }

    /// Records the `before_task_closes` result: a pass closes the team, a failure tells the human once per check.
    ///
    /// `done` holds the records of the gate's answer; the store holds every record of the commit, including the agent
    /// checks the owner asks. Both are read so a stage with either kind of check settles.
    #[expect(
        clippy::too_many_lines,
        reason = "the observed-check wait sits beside the existing acceptance settlement"
    )]
    async fn acceptance_done(&mut self, team: &TeamId, tip: &CommitId, done: &[StageCheckRecord]) -> OwnerResult<()> {
        let Some(found) = self.parts.state.team(team) else {
            return Ok(());
        };
        if !matches!(found.acceptance(), Some(Acceptance::Checking { commit: c, .. }) if c == tip) {
            return Ok(());
        }
        let stage = StageName::BeforeTaskCloses;
        let repo = found.repo().clone();
        let listed = self.closing_checks(team, &repo);
        let checks: Vec<CheckName> = listed.iter().map(|c| c.name().clone()).collect();
        let lead = self.lead_of(team)?;
        // The gate's answer holds the command checks; the store also holds the agent checks the owner records, so both
        // are read, the answer's records first.
        let stored = self.parts.store.load_stage_records(&lead.task).await?;
        let observations = self.parts.store.load_observations(&lead.task).await?;
        let all: Vec<StageCheckRecord> = done.iter().cloned().chain(stored).collect();
        let observing = |name: &CheckName| {
            observations
                .iter()
                .any(|entry| entry.stage == stage && entry.commit == *tip && &entry.check == name)
                || self
                    .watch
                    .stage_observations
                    .contains_key(&(lead.task.clone(), stage, tip.clone(), name.clone()))
        };
        let record = |name: &CheckName| {
            if observing(name) {
                return None;
            }
            all.iter()
                .find(|r| r.stage == stage && r.commit == *tip && &r.check == name)
        };
        let recorded: Vec<StageCheckRecord> = checks.iter().filter_map(&record).cloned().collect();
        if recorded.len() < checks.len() {
            let pending = checks.iter().filter(|name| record(name).is_none()).all(|name| {
                if observing(name) {
                    return true;
                }
                listed.iter().any(|check| {
                    check.name() == name
                        && check.is_agent()
                        && self.stage_agents.has_pending_check(team, stage, tip, name)
                })
            });
            if !pending {
                self.start_acceptance_stage(team, &lead, tip).await?;
            }
            return Ok(());
        }
        let mut failed = recorded;
        failed.retain(|r| r.outcome != StageCheckOutcome::Passed);
        let now = Timestamp::now(&self.parts.clock)?;
        let mut look = Look {
            changed: true,
            ..Look::default()
        };
        if failed.is_empty() {
            let accepted = Acceptance::Accepted {
                at: now,
                by: AcceptanceBy::Checks,
            };
            self.record_acceptance(team, accepted);
            self.close_if_finished(team, &mut look).await?;
            self.finish_look(team, look).await?;
            if self.closed.contains(team) {
                self.cleanup_merged_worktrees(team).await;
            }
            return Ok(());
        }
        let next_look = self.acceptance_next_look(&lead.repo, now)?;
        let failed_acceptance = Acceptance::Failed {
            commit: tip.clone(),
            checks: failed.iter().map(|r| r.check.clone()).collect(),
            since: now,
            next_look,
        };
        let fails_with = |record: &StageCheckRecord, on_fail: OnFail| {
            listed
                .iter()
                .any(|check| check.name() == &record.check && check.on_fail() == on_fail)
        };
        // A follow-up team does not start another one: its own failed follow-up check asks the human.
        let may_follow_up = found.follow_up_of().is_none();
        let asks_human = failed.iter().any(|record| {
            fails_with(record, OnFail::AskHuman) || (!may_follow_up && fails_with(record, OnFail::FollowUpTask))
        });
        let follow_up = if asks_human {
            None
        } else {
            failed.iter().find_map(|record| {
                listed
                    .iter()
                    .find(|check| check.name() == &record.check && check.on_fail() == OnFail::FollowUpTask)
                    .and_then(|check| check.follow_up().map(|file| (record.clone(), file.clone())))
            })
        };
        self.record_acceptance(team, failed_acceptance);
        if asks_human {
            self.ask_acceptance_question(team, &lead, tip, &failed, None, None)
                .await?;
        } else if let Some((record, file)) = follow_up {
            self.start_follow_up(team, &lead, &failed, &record, FollowUpList::File(file))
                .await?;
        } else {
            for record in &failed {
                let notified = (team.clone(), record.check.clone(), tip.clone());
                if !self.watch.acceptance_failures_notified.insert(notified) {
                    continue;
                }
                let values = Variables::new()
                    .with("check", record.check.as_str())
                    .and_then(|v| v.with("team", team.as_str()))
                    .and_then(|v| v.with("outcome", record.outcome.as_str()))
                    .and_then(|v| v.with("commit", tip.as_str()))
                    .and_then(|v| v.with("log", record.log.as_path().display().to_string()));
                self.tell_human_notice(AutopilotNotice::AcceptanceFailed, values, &lead, now, |v, c| {
                    let text = self.parts.team_texts.render(TeamPrompt::NoticeAcceptanceFailed, v)?;
                    Ok(layout_notification(AutopilotNotice::AcceptanceFailed.kind(), c, &text)?)
                });
            }
        }
        self.finish_look(team, look).await?;
        Ok(())
    }

    /// Settles a stage whose checks are all recorded, for the stages that do not poll: the acceptance and the
    /// after-merge checks. A polling stage (`after_pr_published`, `before_pr_merged`) settles in its own look.
    ///
    /// # Errors
    /// [`OwnerError`] when the records or the state cannot be read or kept.
    pub(in crate::daemon::owner) async fn maybe_finish_stage(
        &mut self,
        team: &TeamId,
        task: &TaskId,
        pr: Option<PrNumber>,
        stage: StageName,
        commit: &CommitId,
    ) -> Result<(), OwnerError> {
        let Some(repo) = self.parts.state.team(team).map(|found| found.repo().clone()) else {
            return Ok(());
        };
        // A rerun of an agent check keeps its old record until the new worker answers: do not settle the stage from
        // that stale record while the request is still out with the pool.
        if self.stage_agents.has_pending_at(team, stage, commit) {
            return Ok(());
        }
        let records = match self.parts.store.load_stage_records(task).await {
            Ok(records) => records,
            Err(error) => {
                tracing::warn!(event = LogEvent::HistoryRecordIncomplete.as_str(), team = %team, task = %task, error = %error_chain(&error), "the stage records of a finished stage cannot be read; it is tried again at the next look");
                return Ok(());
            }
        };
        let listed = self.stage_checks(team, &repo, stage);
        let observations = match self.parts.store.load_observations(task).await {
            Ok(observations) => observations,
            Err(error) => {
                tracing::warn!(event = LogEvent::HistoryRecordIncomplete.as_str(), team = %team, task = %task, error = %error_chain(&error), "the observations of a finished stage cannot be read; it is tried again at the next look");
                return Ok(());
            }
        };
        // An observed check that is still running or waiting for its next try keeps its stage open, even while an
        // older failed or timed-out record of a rerun is still on record.
        if listed.iter().any(|check| {
            observations
                .iter()
                .any(|entry| entry.stage == stage && entry.commit == *commit && entry.check == *check.name())
        }) {
            return Ok(());
        }
        let of_commit: Vec<StageCheckRecord> = records
            .into_iter()
            .filter(|record| record.stage == stage && record.commit == *commit)
            .collect();
        if listed
            .iter()
            .any(|check| !of_commit.iter().any(|record| &record.check == check.name()))
        {
            return Ok(());
        }
        match stage {
            StageName::BeforeTaskCloses => self.acceptance_done(team, commit, &of_commit).await,
            StageName::AfterPrMerged => {
                if let Some(pr) = pr {
                    self.after_merge_failures(team, task, pr, commit, &of_commit).await
                } else {
                    tracing::warn!(event = LogEvent::GateCannotStart.as_str(), team = %team, task = %task, "an after-merge stage had no pull request");
                    Ok(())
                }
            }
            _ => Ok(()),
        }
    }

    /// A repository checkout for the stage checks, from the lead worktree or the repository after a restart.
    pub(in crate::daemon::owner) async fn stage_source(
        &self,
        team: &TeamId,
        lead: &Lead,
        stage: StageName,
    ) -> Option<AbsolutePath> {
        if matches!(stage, StageName::BeforeTaskCloses | StageName::AfterPrMerged) {
            return self.checkout_of_repo(&lead.repo).await;
        }
        // The worktree of a finished team is removed on purpose: looking into it would be refused as a changed `.git`
        // and fail the lead (#1105), so a missing one goes straight to the repository's checkout.
        let worktree_exists = self.parts.store.home().worktree_dir(&lead.repo, &lead.task).exists();
        if worktree_exists && let Ok(git) = self.worktree_git(&lead.repo, &lead.task, &lead.agent) {
            match checkout_of(&git).await {
                Ok(checkout) => return Some(checkout),
                Err(error) => {
                    tracing::warn!(event = LogEvent::GitCallFailed.as_str(), team = %team, task = %lead.task, error = %error.message, "the stage checks cannot find the repository checkout of the lead worktree");
                }
            }
        }
        if let Some(checkout) = self.checkout_of_repo(&lead.repo).await {
            Some(checkout)
        } else {
            tracing::warn!(event = LogEvent::GitCallFailed.as_str(), team = %team, task = %lead.task, "the stage checks have no repository checkout left");
            None
        }
    }

    /// Queues the `before_task_closes` checks on `commit`; when none runs the acceptance stays retryable.
    pub(in crate::daemon::owner) async fn start_acceptance_stage(
        &mut self,
        team: &TeamId,
        lead: &Lead,
        commit: &CommitId,
    ) -> OwnerResult<bool> {
        let queued = self
            .start_stage(team, lead, None::<PrNumber>, StageName::BeforeTaskCloses, Some(commit))
            .await;
        let key = (lead.task.clone(), StageName::BeforeTaskCloses, commit.clone());
        if queued || self.watch.stage_runs.contains(&key) {
            return Ok(true);
        }
        self.defer_acceptance(team).await?;
        Ok(false)
    }

    /// Queues the repository's `stage` checks on `commit` for the lead task of `team`, when the rules file lists any.
    pub(super) async fn start_stage(
        &mut self,
        team: &TeamId,
        lead: &Lead,
        pr: impl Into<Option<PrNumber>>,
        stage: StageName,
        commit: Option<&CommitId>,
    ) -> bool {
        let again = if stage == StageName::BeforeTaskCloses {
            RunAgain::Failed
        } else {
            RunAgain::Never
        };
        self.queue_stage(team, lead, pr, stage, commit, again).await
    }

    /// Starts the rerun of the failed `after_pr_merged` checks of pull request `pr` at its merge `commit`, after the
    /// human answered `a`. Returns whether the rerun is queued.
    pub(super) async fn start_after_merge_rerun(
        &mut self,
        team: &TeamId,
        lead: &Lead,
        pr: PrNumber,
        commit: &CommitId,
        checks: &[CheckName],
    ) -> bool {
        self.queue_stage_of(
            team,
            lead,
            pr,
            StageName::AfterPrMerged,
            Some(commit),
            RunAgain::Failed,
            Some(checks),
        )
        .await
    }

    /// Prepares the observed command checks of a stage job: keeps those still observing, starts a new observation for
    /// one without an entry, records a timed-out one, and skips checks that already have a final record. Returns the
    /// checks to run, whether one timed out, and the entries newly written so a refused enqueue can roll them back.
    async fn prepare_observed_checks(
        &mut self,
        team: &TeamId,
        task: &TaskId,
        stage: StageName,
        commit: &CommitId,
        checks: Vec<StageCheck>,
        again: RunAgain,
    ) -> Result<(Vec<StageCheck>, bool, Vec<StageObservation>), OwnerError> {
        let mut observations = self.parts.store.load_observations(task).await?;
        let records = self.parts.store.load_stage_records(task).await?;
        let now = Timestamp::now(&self.parts.clock)?;
        let (mut keep, mut timed_out) = (Vec::with_capacity(checks.len()), false);
        let mut added = Vec::new();
        for check in checks {
            let Some(observe_minutes) = check.observe_minutes() else {
                keep.push(check);
                continue;
            };
            let recorded = records
                .iter()
                .find(|record| record.stage == stage && record.commit == *commit && &record.check == check.name());
            if let Some(record) = recorded
                && !again.reruns(record.outcome)
            {
                observations
                    .retain(|entry| !(entry.stage == stage && entry.commit == *commit && &entry.check == check.name()));
                continue;
            }
            let entry = observations
                .iter()
                .find(|e| e.stage == stage && e.commit == *commit && &e.check == check.name())
                .cloned();
            let Some(entry) = entry else {
                let observation = StageObservation {
                    stage,
                    check: check.name().clone(),
                    commit: commit.clone(),
                    started_at: now,
                };
                observations.push(observation.clone());
                added.push(observation);
                keep.push(check);
                continue;
            };
            let seconds = i64::from(observe_minutes.whole_minutes()).saturating_mul(60);
            let deadline = Timestamp::from_utc(entry.started_at.as_utc() + time::Duration::seconds(seconds))?;
            if now >= deadline {
                self.time_out_observation(team, task, stage, check.name(), commit, observe_minutes)
                    .await?;
                observations.retain(|e| !(e.stage == stage && e.commit == *commit && &e.check == check.name()));
                timed_out = true;
            } else {
                keep.push(check);
            }
        }
        self.parts.store.save_observations(task, &observations).await?;
        Ok((keep, timed_out, added))
    }

    /// Records `check` at `commit` as timed out, appends the timeout note to its observation log, and forgets its
    /// pending try.
    async fn time_out_observation(
        &mut self,
        team: &TeamId,
        task: &TaskId,
        stage: StageName,
        check: &CheckName,
        commit: &CommitId,
        observe_minutes: Minutes,
    ) -> Result<(), OwnerError> {
        let (log, log_path) = open_observation_log(self.parts.store.home(), task, stage, check, commit)
            .await
            .map_err(|source| OwnerError::WriteRecord {
                path: self.parts.store.home().records_dir(task),
                source,
            })?;
        let note = format!("\nnot seen within {} minutes\n", observe_minutes.whole_minutes());
        append_note(&log, &note)
            .await
            .map_err(|source| OwnerError::WriteRecord { path: log, source })?;
        let record = StageCheckRecord::new(
            stage,
            check.clone(),
            commit.clone(),
            StageCheckResult::TimedOut,
            log_path,
            Timestamp::now(&self.parts.clock)?,
        );
        self.parts.store.upsert_stage_record(task, &record).await?;
        tracing::warn!(event = LogEvent::StageCheckFinished.as_str(), team = %team, task = %task, stage = stage.as_str(), check = check.as_str(), commit = commit.as_str(), outcome = record.outcome.as_str(), log = %record.log.as_path().display(), "a stage check finished");
        self.watch
            .stage_observations
            .remove(&(task.clone(), stage, commit.clone(), check.clone()));
        Ok(())
    }

    /// Removes the observation entry of `check` at `commit` from `observations.json`, when it is still there.
    async fn clear_observation_entry(&mut self, task: &TaskId, stage: StageName, commit: &CommitId, check: &CheckName) {
        match self.parts.store.load_observations(task).await {
            Ok(mut observations) => {
                let before = observations.len();
                observations
                    .retain(|entry| !(entry.stage == stage && entry.commit == *commit && &entry.check == check));
                if observations.len() != before
                    && let Err(error) = self.parts.store.save_observations(task, &observations).await
                {
                    tracing::warn!(event = LogEvent::HistoryRecordIncomplete.as_str(), task = %task, stage = stage.as_str(), error = %error_chain(&error), "an accepted team's observation entry cannot be removed");
                }
            }
            Err(error) => {
                tracing::warn!(event = LogEvent::HistoryRecordIncomplete.as_str(), task = %task, error = %error_chain(&error), "the observations of an accepted team cannot be read");
            }
        }
    }

    /// Queues the observed checks whose next try is due, skipping checks of accepted or closed teams and clearing their
    /// stale observation entries.
    pub(in crate::daemon::owner) async fn retry_stage_observations(&mut self) -> Result<(), OwnerError> {
        let now = Timestamp::now(&self.parts.clock)?;
        let due: Vec<_> = self
            .watch
            .stage_observations
            .iter()
            .filter(|(_, p)| p.next_try <= now)
            .map(|((t, s, c, k), p)| (t.clone(), *s, c.clone(), k.clone(), p.team.clone(), p.pr))
            .collect();
        for (task, stage, commit, check, team, pr) in due {
            if self.team_accepted(&team) {
                self.watch
                    .stage_observations
                    .remove(&(task.clone(), stage, commit.clone(), check.clone()));
                self.clear_observation_entry(&task, stage, &commit, &check).await;
                continue;
            }
            let Ok(lead) = self.publisher_of(&team, &task) else {
                tracing::warn!(event = LogEvent::HistoryRecordIncomplete.as_str(), team = %team, task = %task, "a pending stage observation has no lead; it is dropped");
                self.watch
                    .stage_observations
                    .retain(|(pending_task, _, _, _), _| pending_task != &task);
                continue;
            };
            // A retry of an observation may follow a timed-out record of its previous observation: the job must run
            // the check again rather than skip it because that stale record is still on file.
            if !self
                .queue_stage_of(
                    &team,
                    &lead,
                    pr,
                    stage,
                    Some(&commit),
                    RunAgain::Failed,
                    Some(std::slice::from_ref(&check)),
                )
                .await
            {
                tracing::warn!(event = LogEvent::GateCannotStart.as_str(), team = %team, task = %task, stage = stage.as_str(), "an observed stage check cannot be queued again now; it is tried again at the next look");
            }
        }
        Ok(())
    }

    /// The round a stage job of `lead` belongs to: the last round of `team` that the lead is a member of, `None` when the
    /// lead is in none. A closed round stays the round of a job still queued or running for it.
    fn stage_round_of(&self, team: &TeamId, lead: &Lead) -> Option<RoundId> {
        let found = self.parts.state.team(team)?;
        found
            .rounds()
            .iter()
            .rev()
            .find(|round| {
                found
                    .members_in(round.id())
                    .iter()
                    .any(|(_, member)| member.task() == &lead.task)
            })
            .map(|round| round.id().clone())
    }

    /// Queues the checks of `stage` at `commit` with the rerun mode `again`. Returns whether the job is queued, is
    /// already queued or running, or has no check to run; `false` means it was refused and may be tried again.
    async fn queue_stage(
        &mut self,
        team: &TeamId,
        lead: &Lead,
        pr: impl Into<Option<PrNumber>>,
        stage: StageName,
        commit: Option<&CommitId>,
        again: RunAgain,
    ) -> bool {
        self.queue_stage_of(team, lead, pr, stage, commit, again, None).await
    }

    /// Like [`Self::queue_stage`], for the checks named in `only` when it is given; the others of the stage do not run.
    #[expect(
        clippy::too_many_arguments,
        reason = "the stage job's parts, as queue_stage takes them, plus the filter"
    )]
    #[expect(
        clippy::too_many_lines,
        reason = "the observed-check preparation sits beside the existing stage queue"
    )]
    async fn queue_stage_of(
        &mut self,
        team: &TeamId,
        lead: &Lead,
        pr: impl Into<Option<PrNumber>>,
        stage: StageName,
        commit: Option<&CommitId>,
        again: RunAgain,
        only: Option<&[CheckName]>,
    ) -> bool {
        let pr = pr.into();
        let checks: Vec<StageCheck> = self
            .stage_checks(team, &lead.repo, stage)
            .into_iter()
            .filter(|check| match only {
                None => true,
                Some(names) => names.contains(check.name()),
            })
            .collect();
        if checks.is_empty() {
            return true;
        }
        let Some(commit) = commit else {
            tracing::warn!(
                event = LogEvent::GithubCallFailed.as_str(),
                team = %team,
                task = %lead.task,
                pr = %pr.map_or_else(|| "-".to_owned(), |pr| pr.to_string()),
                stage = stage.as_str(),
                "the stage checks are skipped: GitHub reported no merge commit"
            );
            return false;
        };
        // The agent checks of the stage are asked through the pool; the command checks through the gate. Both start
        // here, so that a stage with either kind of check goes on. Boxed to keep the owner's look future compact.
        let run = StageRun::new(pr, stage, commit, again);
        Box::pin(self.start_agent_stage_checks(team, lead, run, &checks)).await;
        let key = (lead.task.clone(), stage, commit.clone());
        if self.watch.stage_runs.contains(&key) {
            return true;
        }
        let command_checks: Vec<StageCheck> = checks.iter().filter(|check| !check.is_agent()).cloned().collect();
        if command_checks.is_empty() {
            // No command check to run: the stage's agent checks are out with the pool or already recorded.
            return true;
        }
        let Some(queue) = self.gate.clone() else {
            tracing::warn!(
                event = LogEvent::GateCannotStart.as_str(),
                team = %team,
                task = %lead.task,
                stage = stage.as_str(),
                "the stage checks are not queued: this daemon runs without a gate service"
            );
            return false;
        };
        let Some(source) = self.stage_source(team, lead, stage).await else {
            return false;
        };
        let (command_checks, timed_out, added) = match self
            .prepare_observed_checks(team, &lead.task, stage, commit, command_checks, again)
            .await
        {
            Ok(prepared) => prepared,
            Err(error) => {
                tracing::warn!(event = LogEvent::HistoryRecordIncomplete.as_str(), team = %team, task = %lead.task, stage = stage.as_str(), error = %error_chain(&error), "the observed stage checks cannot be prepared; they are tried again at the next look");
                return false;
            }
        };
        if timed_out && let Err(error) = Box::pin(self.maybe_finish_stage(team, &lead.task, pr, stage, commit)).await {
            tracing::warn!(event = LogEvent::HistoryRecordIncomplete.as_str(), team = %team, task = %lead.task, stage = stage.as_str(), error = %error_chain(&error), "a stage whose observation timed out cannot settle yet; it is tried again at the next look");
        }
        if command_checks.is_empty() {
            return true;
        }
        let checks: Vec<StageCheckJob> = command_checks.iter().filter_map(StageCheckJob::from_check).collect();
        let job_checks: Vec<CheckName> = checks.iter().map(|check| check.name.clone()).collect();
        let (reply, answer) = oneshot::channel();
        let job = StageJob {
            task: lead.task.clone(),
            team: team.clone(),
            source,
            stage,
            commit: commit.clone(),
            checks,
            again,
            cancel: self.gate_cancel(&lead.task),
            reply,
            round: self.stage_round_of(team, lead),
            ticket: None,
        };
        if let Err(refused) = queue.enqueue_stage(job) {
            if !added.is_empty() {
                match self.parts.store.load_observations(&lead.task).await {
                    Ok(mut observations) => {
                        observations.retain(|entry| {
                            !added.iter().any(|new| {
                                new.stage == entry.stage && new.commit == entry.commit && new.check == entry.check
                            })
                        });
                        if let Err(error) = self.parts.store.save_observations(&lead.task, &observations).await {
                            tracing::warn!(event = LogEvent::HistoryRecordIncomplete.as_str(), team = %team, task = %lead.task, stage = stage.as_str(), error = %error_chain(&error), "the observations of a refused stage job cannot be rolled back");
                        }
                    }
                    Err(error) => {
                        tracing::warn!(event = LogEvent::HistoryRecordIncomplete.as_str(), team = %team, task = %lead.task, stage = stage.as_str(), error = %error_chain(&error), "the observations of a refused stage job cannot be read to roll back");
                    }
                }
            }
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
                stage = stage.as_str(),
                "the stage checks are not queued"
            );
            return false;
        }
        self.watch.stage_runs.insert(key.clone());
        self.watch.stage_job_checks.insert(key, job_checks);
        let (task, team, stage, commit) = (lead.task.clone(), team.clone(), stage, commit.clone());
        self.watch.stage_answers.spawn(async move {
            let result = match answer.await {
                Ok(result) => result,
                Err(error) => Err(Failure {
                    kind: FailureKind::Internal,
                    message: format!("the stage service ended without an answer: {error}"),
                }),
            };
            StageAnswer {
                task,
                team,
                pr,
                stage,
                commit,
                result,
            }
        });
        true
    }

    /// Queues the `after_pr_merged` checks of pull request `pr` right after the harness merged it.
    ///
    /// `commit` is the merge commit the harness recorded. `None` means none was recorded: the checks are then skipped
    /// with a warning, and the merge stays as it is. The call never fails. Restart recovery looks for the merge commit
    /// in the base branch's history separately; this call does not.
    pub(super) async fn start_after_pr_merged_stage(
        &mut self,
        team: &TeamId,
        lead: &Lead,
        pr: PrNumber,
        commit: Option<&CommitId>,
    ) {
        self.start_stage(team, lead, pr, StageName::AfterPrMerged, commit).await;
    }

    /// Whether the approved pull request `pr` may merge after its `after_pr_published` checks at its tip.
    ///
    /// # Errors
    /// [`OwnerError`] when the check records or the state cannot be kept.
    pub(super) async fn after_pr_published_ready(
        &mut self,
        pulls: &Pulls,
        team: &TeamId,
        lead: &Lead,
        pr: &PullRequest,
        items: &[ItemId],
        look: &mut Look,
    ) -> Result<bool, OwnerError> {
        let Some(configured) = self.config_for_team(team).repo(&lead.repo) else {
            return Ok(true);
        };
        if configured.stages().checks(StageName::AfterPrPublished).is_empty() {
            return Ok(true);
        }
        let Some(tip) = self.approved_tip(team, lead, pr).await else {
            return Ok(false);
        };
        let site = Site { pulls, team, lead };
        self.stage_checks_ready(StageName::AfterPrPublished, &site, pr, items, &tip, look)
            .await
    }

    /// Whether the `before_pr_merged` checks of an integration team's approved `pr` passed at its approved tip, which is
    /// then the head GitHub is asked to merge. A team without these checks merges GitHub's head, as before.
    ///
    /// # Errors
    /// [`OwnerError`] when the check records or the state cannot be kept.
    pub(super) async fn approved_tip_ready_to_merge(
        &mut self,
        pulls: &Pulls,
        team: &TeamId,
        lead: &Lead,
        pr: &PullRequest,
        items: &[ItemId],
        look: &mut Look,
    ) -> Result<IntegrationReady, OwnerError> {
        let Some(configured) = self.config_for_team(team).repo(&lead.repo) else {
            return Ok(IntegrationReady::Unchecked);
        };
        if configured.stages().checks(StageName::BeforePrMerged).is_empty() {
            return Ok(IntegrationReady::Unchecked);
        }
        let Some(tip) = self.approved_tip(team, lead, pr).await else {
            return Ok(IntegrationReady::Waits);
        };
        let site = Site { pulls, team, lead };
        if self
            .stage_checks_ready(StageName::BeforePrMerged, &site, pr, items, &tip, look)
            .await?
        {
            Ok(IntegrationReady::Checked(tip))
        } else {
            Ok(IntegrationReady::Waits)
        }
    }

    /// The approved tip of `pr` on its branch in the lead's worktree, or `None` when it cannot be read: the look waits
    /// and says why in a warning.
    async fn approved_tip(&self, team: &TeamId, lead: &Lead, pr: &PullRequest) -> Option<CommitId> {
        let git = match self.worktree_git(&lead.repo, &lead.task, &lead.agent) {
            Ok(git) => git,
            Err(error) => {
                tracing::warn!(event = LogEvent::GitCallFailed.as_str(), team = %team, task = %lead.task, error = %error_chain(&error), "the approved tip of the pull request cannot be read for its stage checks");
                return None;
            }
        };
        match git.reviewed_tip(&pr.branch).await {
            Ok(Some(tip)) => Some(tip),
            Ok(None) => None,
            Err(error) => {
                tracing::warn!(event = LogEvent::GitCallFailed.as_str(), team = %team, task = %lead.task, error = %error_chain(&error), "the approved tip of the pull request cannot be read for its stage checks");
                None
            }
        }
    }

    /// Whether the checks of `stage` passed at `commit`, the commit `pr` of `site` would take: a missing result starts the
    /// checks and holds the merge, a failed one sends `items` back to fix it (or asks the human at the fix-pass limit),
    /// and a question already asked about `commit` answers for it.
    ///
    /// # Errors
    /// [`OwnerError`] when the check records or the state cannot be kept.
    pub(super) async fn stage_checks_ready(
        &mut self,
        stage: StageName,
        site: &Site<'_>,
        pr: &PullRequest,
        items: &[ItemId],
        commit: &CommitId,
        look: &mut Look,
    ) -> Result<bool, OwnerError> {
        let (team, lead) = (site.team, site.lead);
        let Some(configured) = self.config_for_team(team).repo(&lead.repo) else {
            return Ok(true);
        };
        let checks = configured.stages().checks(stage);
        if checks.is_empty() {
            return Ok(true);
        }
        let records = match self.parts.store.load_stage_records(&lead.task).await {
            Ok(records) => records,
            Err(error) => {
                tracing::warn!(event = LogEvent::HistoryRecordIncomplete.as_str(), team = %team, task = %lead.task, error = %error_chain(&error), "the stage records of the pull request cannot be read; its merge waits");
                return Ok(false);
            }
        };
        let result_for = |name: &str| {
            records
                .iter()
                .find(|record| record.stage == stage && record.commit == *commit && record.check.as_str() == name)
        };
        if checks.iter().any(|check| result_for(check.name().as_str()).is_none()) {
            self.start_stage(team, lead, pr.number, stage, Some(commit)).await;
            return Ok(false);
        }
        let failed: Vec<StageCheckRecord> = checks
            .iter()
            .filter_map(|check| result_for(check.name().as_str()))
            .filter(|record| record.outcome != StageCheckOutcome::Passed)
            .cloned()
            .collect();
        if failed.is_empty() {
            return Ok(true);
        }
        if let Some(question) = self.stage_question_for(&lead.task, commit, stage).cloned() {
            // A refusal whose items did not all go back is applied again here, until they have.
            if question.state == StageQuestionState::Refused && !question.applied {
                let located = self.locate(&lead.task)?;
                let applied = self.apply_stage_answer(&located, &lead.task, question.clone()).await;
                self.held_when_file_full(&lead.task, commit, applied)?;
            }
            return Ok(question.state == StageQuestionState::Allowed);
        }
        self.send_back_stage_failures(site, pr, items, commit, &failed, look)
            .await?;
        Ok(false)
    }

    /// Renders the findings of the failed checks and sends them back, waiting at the fix-pass limit.
    async fn send_back_stage_failures(
        &mut self,
        site: &Site<'_>,
        pr: &PullRequest,
        items: &[ItemId],
        tip: &CommitId,
        failed: &[StageCheckRecord],
        look: &mut Look,
    ) -> Result<(), OwnerError> {
        let (pulls, team, lead) = (site.pulls, site.team, site.lead);
        // The failed checks of one call belong to one stage: the stage of the first names it. Nothing failed, nothing
        // to send back.
        let Some(stage) = failed.first().map(|record| record.stage) else {
            return Ok(());
        };
        let mut findings = Vec::with_capacity(failed.len());
        for record in failed {
            let tail = match read_log_tail(record.log.as_path()).await {
                Ok(tail) => tail,
                Err(error) => {
                    tracing::warn!(event = LogEvent::GateLogCopyFailed.as_str(), path = %record.log.as_path().display(), error = %error, "the log of a failed stage check cannot be read; its finding has no output");
                    format!("(the log {} cannot be read: {error})", record.log.as_path().display())
                }
            };
            let values = Variables::new()
                .with("stage", record.stage.as_str())?
                .with("check", record.check.as_str())?
                .with("commit", record.commit.as_str())?
                .with("outcome", record.outcome.as_str())?
                .with("tail", tail)?;
            findings.push(Finding {
                severity: Severity::Blocker,
                rule: "stage".to_owned(),
                place: format!("{}/{}", record.stage.as_str(), record.check.as_str()),
                text: pulls.texts().render(AutopilotPrompt::StageFinding, &values)?,
                check: format!(
                    "{} {} passes at {}",
                    record.stage.as_str(),
                    record.check.as_str(),
                    record.commit.as_str()
                ),
            });
        }
        let report = Report {
            findings,
            answers: Vec::new(),
        };
        let (started, held) = self.send_back_stage_items(team, lead, pr, items, &report)?;
        if !started.is_empty() {
            look.changed = true;
            for id in started {
                let round = self.round_of_item(team, id)?;
                look.events.push(EventKind::ItemStatus {
                    team: team.clone(),
                    item: id,
                    round,
                    status: ItemStatus::InProgress,
                });
            }
            self.look_at(team);
            return Ok(());
        }
        match held {
            Some(StageSendBack::Limit) => {
                self.ask_stage_question(site, pr, items, tip, failed, &report).await?;
                self.note_stage_limit_held(team, lead, pr, tip, stage, failed);
            }
            Some(StageSendBack::NoMember) => self.note_stage_limit_held(team, lead, pr, tip, stage, failed),
            Some(StageSendBack::Started) | None => {}
        }
        Ok(())
    }

    /// Sends the approved items `items` back to fix `report`; returns the started items and the outcome that held
    /// the others, the fix-pass limit before no member.
    pub(super) fn send_back_stage_items(
        &mut self,
        team: &TeamId,
        lead: &Lead,
        pr: &PullRequest,
        items: &[ItemId],
        report: &Report,
    ) -> Result<(Vec<ItemId>, Option<StageSendBack>), OwnerError> {
        let (mut started, mut held) = (Vec::new(), None);
        for id in items {
            match self.send_back_for_stage(team, *id, lead, pr, report)? {
                StageSendBack::Started => started.push(*id),
                StageSendBack::Limit => held = Some(StageSendBack::Limit),
                StageSendBack::NoMember => held = held.or(Some(StageSendBack::NoMember)),
            }
        }
        Ok((started, held))
    }

    /// Logs once for each task, stage and approved tip that its failed checks of `stage` hold the merge at the fix-pass
    /// limit or with no member to fix. Each failed check was already logged as `stage_check_finished` when it finished,
    /// so this is an info `checks_decided` decision: a warn-level record would need an event of its own.
    fn note_stage_limit_held(
        &mut self,
        team: &TeamId,
        lead: &Lead,
        pr: &PullRequest,
        tip: &CommitId,
        stage: StageName,
        failed: &[StageCheckRecord],
    ) {
        if !self
            .watch
            .stage_limit_warned
            .insert((lead.task.clone(), tip.clone(), stage))
        {
            return;
        }
        let checks = failed
            .iter()
            .map(|record| record.check.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        tracing::info!(
            event = LogEvent::ChecksDecided.as_str(),
            outcome = "stage_limit_held",
            team = %team,
            task = %lead.task,
            pr = %pr.number,
            stage = stage.as_str(),
            checks = %checks,
            commit = %tip,
            "the {} checks failed at the fix-pass limit or with no member to fix; the merge waits",
            stage.as_str()
        );
    }

    /// Sends the approved item `id` back to fix `report` as a review of `lead`'s task by the stage.
    pub(super) fn send_back_for_stage(
        &mut self,
        team: &TeamId,
        id: ItemId,
        lead: &Lead,
        pr: &PullRequest,
        report: &Report,
    ) -> Result<StageSendBack, OwnerError> {
        let now = Timestamp::now(&self.parts.clock)?;
        let found = self.parts.state.team(team).ok_or_else(|| lost_team(team))?;
        let progress = found.item(id).ok_or_else(|| lost_item(team, id))?;
        let policy = RoundPolicy::new(found.merge(), self.parts.settings.config_for(found.repo()).review());
        let extra = progress
            .findings()
            .and_then(|ledger| ledger.verification())
            .map_or(0, |context| context.extra_fix_passes);
        let passes = count(progress.review_requested_fix_passes());
        if passes >= policy.fix_passes.saturating_add(extra) {
            return Ok(StageSendBack::Limit);
        }
        let Some((assignee, branch)) = self.fix_assignment(team, id, pr)? else {
            return Ok(StageSendBack::NoMember);
        };
        let review = Review {
            reviewer: "stage".parse()?,
            task: lead.task.clone(),
            requested_at: now,
            outcome: ReviewOutcome::Submitted {
                verdict: ReviewVerdict::RequestChanges,
                at: now,
            },
        };
        let pass = NonZeroU32::MIN.saturating_add(passes);
        let mut team_mut = self.parts.state.team_mut(team).ok_or_else(|| lost_team(team))?;
        let mut item = team_mut.item_mut(id).ok_or_else(|| lost_item(team, id))?;
        item.send_back_for_stage(review.clone(), assignee, branch)
            .map_err(|source| OwnerError::Item {
                team: team.clone(),
                item: id,
                source,
            })?;
        if item.findings().is_none() {
            item.start_findings();
        }
        if let Some(ledger) = item.findings_mut() {
            ledger.record(lead.task.clone(), report.clone());
            ledger.finish(std::slice::from_ref(&review), pass)?;
        }
        tracing::info!(event = LogEvent::ItemPhaseChanged.as_str(), team = %team, item = %id, phase = "fixing", pr = %pr.number, task = %lead.task, "a failed stage check sends the item back to fix its findings");
        Ok(StageSendBack::Started)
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

    /// Handles the failed `after_pr_merged` checks in `records`: a check with `on_fail = "ask_human"` is kept as a
    /// question of the lead, a `follow_up_task` check starts its follow-up team, and the others tell the human once,
    /// as `notify` does.
    ///
    /// # Errors
    /// [`OwnerError`] when the question cannot be kept or asked.
    async fn after_merge_failures(
        &mut self,
        team: &TeamId,
        task: &TaskId,
        pr: PrNumber,
        commit: &CommitId,
        records: &[StageCheckRecord],
    ) -> Result<(), OwnerError> {
        // Without a lead the notice path logs the missing lead and tells nobody, as before.
        let Ok(lead) = self.lead_of(team) else {
            return self.notify_stage_failures(team, task, pr, records);
        };
        self.finish_after_merge_rerun(&lead.task, pr, commit).await?;
        let checks = self.stage_checks(team, &lead.repo, StageName::AfterPrMerged);
        let follow_up_team = self.is_follow_up_team(team);
        let told: Vec<StageCheckRecord> = records
            .iter()
            .filter(|record| record.outcome != StageCheckOutcome::Passed)
            .filter(|record| {
                !checks.iter().any(|check| {
                    check.name() == &record.check
                        && (asks_human(check, follow_up_team) || check.on_fail() == OnFail::FollowUpTask)
                })
            })
            .cloned()
            .collect();
        self.notify_stage_failures(team, task, pr, &told)?;
        // A failure may come from an earlier job, before a restart: the follow-ups and the question take every failed
        // check of the commit on record, not only this job's.
        let stored = self.parts.store.load_stage_records(task).await?;
        if !follow_up_team {
            Box::pin(self.start_after_merge_follow_ups(team, task, pr, commit, &stored)).await?;
        }
        if !checks.iter().any(|check| asks_human(check, follow_up_team)) {
            return Ok(());
        }
        self.reconcile_after_merge_failures(team, task, pr, commit, &stored)
            .await
    }

    /// Finishes a stage job. An `after_pr_merged` job tells the human once for each failed or timed-out check; an
    /// `after_pr_published` job tells nobody, because the merge reads its results at the approved tip.
    pub(in crate::daemon::owner) async fn stage_answer_done(
        &mut self,
        joined: Result<(tokio::task::Id, StageAnswer), tokio::task::JoinError>,
    ) -> Result<(), OwnerError> {
        let (_, answer) = joined.map_err(OwnerError::StageAnswer)?;
        let StageAnswer {
            task,
            team,
            pr,
            stage,
            commit,
            result,
        } = answer;
        let run_key = (task.clone(), stage, commit.clone());
        self.watch.stage_runs.remove(&run_key);
        let job_checks = self.watch.stage_job_checks.remove(&run_key).unwrap_or_default();
        let records = match result {
            Ok(records) => records,
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::GateCannotStart.as_str(),
                    team = %team,
                    task = %task,
                    pr = %pr.map_or_else(|| "-".to_owned(), |pr| pr.to_string()),
                    error = %error.message,
                    "a stage job did not finish"
                );
                if stage == StageName::BeforeTaskCloses
                    && !self
                        .parts
                        .state
                        .team(&team)
                        .and_then(Team::acceptance)
                        .is_some_and(|acceptance| matches!(acceptance, Acceptance::Accepted { .. }))
                {
                    self.defer_acceptance(&team).await?;
                }
                return Ok(());
            }
        };
        if let Some(repo) = self.parts.state.team(&team).map(|found| found.repo().clone()) {
            let now = Timestamp::now(&self.parts.clock)?;
            let observations = self.parts.store.load_observations(&task).await?;
            for check in self
                .stage_checks(&team, &repo, stage)
                .into_iter()
                .filter(|check| check.observe_minutes().is_some() && job_checks.contains(check.name()))
            {
                let key = (task.clone(), stage, commit.clone(), check.name().clone());
                let observation = observations
                    .iter()
                    .find(|entry| entry.stage == stage && entry.commit == commit && &entry.check == check.name());
                let passed = records.iter().any(|record| {
                    record.stage == stage
                        && record.commit == commit
                        && &record.check == check.name()
                        && record.outcome == StageCheckOutcome::Passed
                });
                if passed {
                    self.watch.stage_observations.remove(&key);
                    continue;
                }
                let Some(observation) = observation else {
                    self.watch.stage_observations.remove(&key);
                    continue;
                };
                let Some(observe_minutes) = check.observe_minutes() else {
                    continue;
                };
                let observe_seconds = i64::from(observe_minutes.whole_minutes()).saturating_mul(60);
                let every_seconds = i64::from(check.every_minutes().whole_minutes()).saturating_mul(60);
                let deadline =
                    Timestamp::from_utc(observation.started_at.as_utc() + time::Duration::seconds(observe_seconds))?;
                let due = Timestamp::from_utc(now.as_utc() + time::Duration::seconds(every_seconds))?;
                let next_try = if due.as_utc() < deadline.as_utc() {
                    due
                } else {
                    deadline
                };
                self.watch.stage_observations.insert(
                    key,
                    PendingStageObservation {
                        team: team.clone(),
                        pr,
                        next_try,
                    },
                );
            }
        }
        if stage == StageName::BeforeTaskCloses {
            return self.acceptance_done(&team, &commit, &records).await;
        }
        if stage == StageName::AfterPrMerged {
            // The stage may also hold agent checks: it settles only when every check of the commit has its record.
            // Boxed to keep the gate answer's future compact.
            Box::pin(self.maybe_finish_stage(&team, &task, pr, stage, &commit)).await?;
        }
        self.look_at(&team);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
