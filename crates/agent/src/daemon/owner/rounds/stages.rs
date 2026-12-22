//! The `[repo.stages]` checks around a pull request: `after_pr_published` on each tip pushed to it, whose results the
//! merge reads, and `after_pr_merged` queued on the gate service's stage lane right after a successful merge, when the
//! human is told once for each failed or timed-out check.

use super::super::removal::checkout_of;
use super::publish::Site;
use super::{AutopilotNotice, Lead, Owner, OwnerError, Pulls};
use crate::daemon::gate::{RunAgain, StageCheckJob, StageJob, StageNotQueued};
use crate::daemon::merge::count;
use crate::daemon::notice::NoticeKind;
use crate::daemon::owner::teams::Look;
use crate::daemon::pr::publisher_of_pr;
use agent_core::config::{AbsolutePath, CheckName, StageName};
use agent_core::decide::round::RoundPolicy;
use agent_core::history::{HistoryEvent, Record};
use agent_core::ids::{ItemId, TaskId, TeamId};
use agent_core::log::LogEvent;
use agent_core::prompt::{AutopilotPrompt, TeamPrompt, Variables};
use agent_core::protocol::{EventKind, Failure, FailureKind};
use agent_core::review_findings::{Finding, Report, Severity};
use agent_core::state::{
    Acceptance, AcceptanceBy, CommitId, Completion, ItemPhase, PrNumber, PullRequest, Review, ReviewOutcome,
    StageCheckOutcome, StageCheckRecord, StageQuestionState, Team, Timestamp,
};
use agent_core::status::{ItemStatus, ReviewVerdict};
use agent_runtime::history::Reader;
use agent_runtime::process::error_chain;
use std::collections::{HashMap, HashSet};
use std::num::NonZeroU32;
use std::path::Path;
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

/// How many bytes from the end of a failed check's log its finding reads.
const STAGE_LOG_TAIL_BYTES: u64 = 64 * 1024;

/// How many of the newest lines of a failed check's log the finding shows.
const STAGE_LOG_TAIL_LINES: usize = 30;

/// How many characters of one line of a failed check's log the finding keeps. The stage question record stores every
/// finding as JSON, where a control byte takes six bytes: a longer line would let a few checks outgrow the file limit.
const STAGE_LOG_LINE_CHARS: usize = 128;

/// Makes one line of a check's output safe to keep in a finding: a control character other than a tab becomes
/// U+FFFD, and a line longer than [`STAGE_LOG_LINE_CHARS`] is cut and marked.
fn bounded_line(line: &str) -> String {
    let mut kept: String = line
        .chars()
        .map(|c| if c.is_control() && c != '\t' { '\u{FFFD}' } else { c })
        .take(STAGE_LOG_LINE_CHARS)
        .collect();
    if line.chars().count() > STAGE_LOG_LINE_CHARS {
        kept.push_str(" (line cut)");
    }
    kept
}

/// Reads at most the last [`STAGE_LOG_TAIL_LINES`] lines of the log at `path`, from at most its last
/// [`STAGE_LOG_TAIL_BYTES`] bytes; a cut start is marked.
async fn read_log_tail(path: &Path) -> std::io::Result<String> {
    use std::io::{Error, SeekFrom};
    use tokio::io::{AsyncReadExt, AsyncSeekExt};
    let mut file = tokio::fs::File::open(path).await?;
    let len = file.metadata().await?.len();
    let read_len = len.min(STAGE_LOG_TAIL_BYTES);
    let size = usize::try_from(read_len).map_err(Error::other)?;
    let offset = i64::try_from(read_len).map_err(Error::other)?;
    file.seek(SeekFrom::End(-offset)).await?;
    let mut bytes = vec![0; size];
    file.read_exact(&mut bytes).await?;
    let truncated = read_len < len;
    // A cut start can fall inside a multi-byte character; a newline byte never does, so the partial first line is
    // dropped at the first newline before the bytes are decoded.
    let whole: &[u8] = if truncated {
        let empty: &[u8] = &[];
        // No newline at all: the whole read is one partial line, so nothing is left to show.
        bytes
            .iter()
            .position(|&byte| byte == b'\n')
            .map_or(empty, |at| bytes.get(at + 1..).unwrap_or(empty))
    } else {
        &bytes
    };
    // A byte that is not UTF-8 becomes U+FFFD: the fixer still gets the lines, which a strict decode would drop.
    let body = String::from_utf8_lossy(whole);
    let mut lines: Vec<String> = body
        .lines()
        .rev()
        .take(STAGE_LOG_TAIL_LINES)
        .map(bounded_line)
        .collect();
    lines.reverse();
    if truncated {
        lines.insert(0, "(earlier log lines omitted)".to_owned());
    }
    Ok(lines.join("\n"))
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
                self.start_stage(&team_id, &lead, pull.number, StageName::AfterPrMerged, Some(&commit))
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

    /// Origin's base commit read from the repository checkout of `lead`.
    async fn acceptance_base_tip(&self, team: &TeamId, lead: &Lead) -> Option<CommitId> {
        let base = self
            .base_branch(&lead.repo)
            .inspect_err(|error| warn_git(lead, error, "base branch"))
            .ok()?;
        let Some(source) = self.checkout_of_repo(&lead.repo).await else {
            tracing::warn!(
                event = LogEvent::GitCallFailed.as_str(),
                team = %team,
                task = %lead.task,
                "the acceptance checks have no repository checkout"
            );
            return None;
        };
        let identity = agent_runtime::git::CommitIdentity::for_agent(self.parts.settings.config.git(), &lead.agent);
        let git = self.git_for_checkout(&source, identity);
        self.base_tip(&lead.repo, &git, &base)
            .await
            .inspect_err(|error| warn_git(lead, error, "base tip"))
            .ok()
    }

    /// Starts the acceptance checks of a finished team that waits in `pending` on origin's base tip.
    pub(in crate::daemon::owner) async fn begin_acceptance(
        &mut self,
        team: &TeamId,
        look: &mut Look,
    ) -> Result<(), OwnerError> {
        let lead = self.lead_of(team)?;
        let Some(commit) = self.acceptance_base_tip(team, &lead).await else {
            return Ok(());
        };
        let now = Timestamp::now(&self.parts.clock)?;
        let Some(mut found) = self.parts.state.team_mut(team) else {
            return Ok(());
        };
        found.record_acceptance(Acceptance::Checking {
            commit: commit.clone(),
            since: now,
        });
        look.changed = true;
        tracing::info!(
            event = LogEvent::TeamChanged.as_str(),
            team = %team,
            change = "accepting",
            "a finished team is accepting: its before_task_closes checks run on the base branch"
        );
        self.start_acceptance_stage(team, &lead, &commit, RunAgain::Failed)
            .await;
        Ok(())
    }

    /// Tries a failed acceptance again after `retry_minutes`: origin's base tip is read anew and failed checks run
    /// again; on a new commit every check runs.
    pub(in crate::daemon::owner) async fn retry_acceptance(
        &mut self,
        team: &TeamId,
        look: &mut Look,
    ) -> Result<(), OwnerError> {
        let lead = self.lead_of(team)?;
        let failed_before = self
            .parts
            .state
            .team(team)
            .and_then(|found| found.acceptance().cloned());
        let Some(commit) = self.acceptance_base_tip(team, &lead).await else {
            return Ok(());
        };
        if let Some(Acceptance::Failed {
            commit: failed_commit,
            checks,
            ..
        }) = failed_before
            && failed_commit == commit
        {
            for check in checks {
                self.watch
                    .acceptance_failures_notified
                    .insert((team.clone(), check, commit.clone()));
            }
        }
        let now = Timestamp::now(&self.parts.clock)?;
        let Some(mut found) = self.parts.state.team_mut(team) else {
            return Ok(());
        };
        found.record_acceptance(Acceptance::Checking {
            commit: commit.clone(),
            since: now,
        });
        look.changed = true;
        self.start_acceptance_stage(team, &lead, &commit, RunAgain::Failed)
            .await;
        Ok(())
    }

    /// Re-queues the `before_task_closes` checks of every team whose acceptance was checking when the daemon stopped.
    pub(in crate::daemon::owner) async fn recover_acceptance(&mut self) -> Result<(), OwnerError> {
        let checking: Vec<(TeamId, CommitId)> = self
            .parts
            .state
            .teams()
            .iter()
            .filter_map(|team| match team.acceptance() {
                Some(Acceptance::Checking { commit, .. }) => Some((team.id().clone(), commit.clone())),
                _ => None,
            })
            .collect();
        for (team_id, commit) in checking {
            let lead = match self.lead_of(&team_id) {
                Ok(lead) => lead,
                Err(error) => {
                    tracing::warn!(
                        event = LogEvent::HistoryRecordIncomplete.as_str(),
                        team = %team_id,
                        error = %error_chain(&error),
                        "the lead of a checking team cannot be found; its acceptance checks are skipped"
                    );
                    continue;
                }
            };
            self.start_acceptance_stage(&team_id, &lead, &commit, RunAgain::Failed)
                .await;
        }
        Ok(())
    }

    /// Tells the human once for each failed or timed-out acceptance check `records` on `commit`.
    fn notify_acceptance_failures(
        &mut self,
        team: &TeamId,
        lead: &Lead,
        commit: &CommitId,
        records: &[StageCheckRecord],
        now: Timestamp,
    ) {
        for record in records {
            if record.outcome == StageCheckOutcome::Passed {
                continue;
            }
            if !self
                .watch
                .acceptance_failures_notified
                .insert((team.clone(), record.check.clone(), commit.clone()))
            {
                continue;
            }
            let values = Variables::new()
                .with("check", record.check.as_str())
                .and_then(|values| values.with("team", team.as_str()))
                .and_then(|values| values.with("outcome", record.outcome.as_str()))
                .and_then(|values| values.with("commit", commit.as_str()))
                .and_then(|values| values.with("log", record.log.as_path().display().to_string()));
            let Ok(values) = values else {
                tracing::error!(
                    event = LogEvent::NotificationFailed.as_str(),
                    team = %team,
                    task = %lead.task,
                    "the acceptance failure notification has invalid variables"
                );
                continue;
            };
            let context = match self.notice_context_for(&lead.task, now, None, None) {
                Ok(context) => context,
                Err(error) => {
                    tracing::error!(
                        event = LogEvent::NotificationFailed.as_str(),
                        team = %team,
                        task = %lead.task,
                        error = %error_chain(&error),
                        "the acceptance failure notification has no task context"
                    );
                    continue;
                }
            };
            let notification = match self.render_team_notice(
                NoticeKind::Failed,
                TeamPrompt::NoticeAcceptanceFailed,
                &values,
                &context,
            ) {
                Ok(notification) => notification,
                Err(error) => {
                    tracing::error!(
                        event = LogEvent::NotificationFailed.as_str(),
                        team = %team,
                        task = %lead.task,
                        error = %error_chain(&error),
                        "the acceptance failure notification cannot be made"
                    );
                    continue;
                }
            };
            match self.locate(&lead.task) {
                Ok(located) => self.notify(now, &located, &lead.task, notification),
                Err(error) => tracing::error!(
                    event = LogEvent::NotificationFailed.as_str(),
                    team = %team,
                    task = %lead.task,
                    error = %error_chain(&error),
                    "the acceptance failure notification has no task to be about"
                ),
            }
        }
    }

    /// Records the result of the `before_task_closes` job on `commit`: a pass accepts and closes the team, a failure
    /// records the failed checks and tells the human once for each of them and commit.
    async fn acceptance_stage_answer_done(
        &mut self,
        team_id: &TeamId,
        commit: &CommitId,
        records: &[StageCheckRecord],
    ) -> Result<(), OwnerError> {
        let Some(team) = self.parts.state.team(team_id) else {
            return Ok(());
        };
        let Some(Acceptance::Checking { commit: expected, .. }) = team.acceptance() else {
            return Ok(());
        };
        if expected != commit {
            return Ok(());
        }
        let checks: Vec<CheckName> = self
            .config_for_team(team_id)
            .repo(team.repo())
            .map(|repo| {
                repo.stages()
                    .checks(StageName::BeforeTaskCloses)
                    .iter()
                    .map(|check| check.name().clone())
                    .collect()
            })
            .unwrap_or_default();
        let result_for = |name: &str| {
            records.iter().find(|record| {
                record.stage == StageName::BeforeTaskCloses && record.commit == *commit && record.check.as_str() == name
            })
        };
        let lead = self.lead_of(team_id)?;
        if checks.iter().any(|name| result_for(name.as_str()).is_none()) {
            self.start_acceptance_stage(team_id, &lead, commit, RunAgain::Failed)
                .await;
            return Ok(());
        }
        let failed: Vec<StageCheckRecord> = checks
            .iter()
            .filter_map(|name| result_for(name.as_str()))
            .filter(|record| record.outcome != StageCheckOutcome::Passed)
            .cloned()
            .collect();
        if failed.is_empty() {
            let now = Timestamp::now(&self.parts.clock)?;
            let Some(mut found) = self.parts.state.team_mut(team_id) else {
                return Ok(());
            };
            found.record_acceptance(Acceptance::Accepted {
                at: now,
                by: AcceptanceBy::Checks,
            });
            let mut look = Look {
                events: Vec::new(),
                changed: true,
            };
            self.close_if_finished(team_id, &mut look).await?;
            self.finish_look(team_id, look).await?;
            if self.closed.contains(team_id) {
                self.cleanup_merged_worktrees(team_id).await;
            }
            return Ok(());
        }
        let now = Timestamp::now(&self.parts.clock)?;
        let retry = self
            .config_for_team(team_id)
            .repo(team.repo())
            .map_or(std::time::Duration::from_secs(600), |repo| {
                repo.stages().retry().as_duration()
            });
        let retry_seconds = i64::try_from(retry.as_secs()).unwrap_or(i64::MAX);
        let next_look = Timestamp::from_utc(now.as_utc() + time::Duration::seconds(retry_seconds))?;
        let failed_names: Vec<CheckName> = checks
            .iter()
            .filter(|name| result_for(name.as_str()).is_some_and(|record| record.outcome != StageCheckOutcome::Passed))
            .cloned()
            .collect();
        let Some(mut found) = self.parts.state.team_mut(team_id) else {
            return Ok(());
        };
        found.record_acceptance(Acceptance::Failed {
            commit: commit.clone(),
            checks: failed_names,
            since: now,
            next_look,
        });
        self.notify_acceptance_failures(team_id, &lead, commit, &failed, now);
        let look = Look {
            events: Vec::new(),
            changed: true,
        };
        self.finish_look(team_id, look).await?;
        Ok(())
    }

    /// A repository checkout for the stage checks, from the lead worktree or the repository after a restart.
    async fn stage_source(&self, team: &TeamId, lead: &Lead) -> Option<AbsolutePath> {
        if let Ok(git) = self.worktree_git(&lead.repo, &lead.task, &lead.agent) {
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

    /// Queues the repository's `stage` checks on `commit` for the lead task of `team`, when the rules file lists any.
    pub(super) async fn start_stage(
        &mut self,
        team: &TeamId,
        lead: &Lead,
        pr: PrNumber,
        stage: StageName,
        commit: Option<&CommitId>,
    ) {
        self.start_stage_job(team, lead, Some(pr), stage, commit, RunAgain::Never)
            .await;
    }

    /// Queues the `before_task_closes` checks of a finished team on its base branch commit.
    async fn start_acceptance_stage(&mut self, team: &TeamId, lead: &Lead, commit: &CommitId, again: RunAgain) {
        self.start_stage_job(team, lead, None, StageName::BeforeTaskCloses, Some(commit), again)
            .await;
    }

    /// Queues the repository's `stage` checks on `commit` for the lead task of `team`, when the rules file lists any.
    async fn start_stage_job(
        &mut self,
        team: &TeamId,
        lead: &Lead,
        pr: Option<PrNumber>,
        stage: StageName,
        commit: Option<&CommitId>,
        again: RunAgain,
    ) {
        let Some(configured) = self.config_for_team(team).repo(&lead.repo) else {
            return;
        };
        let checks = configured.stages().checks(stage);
        if checks.is_empty() {
            return;
        }
        let Some(commit) = commit else {
            let pr_label = pr.map_or_else(|| "-".to_owned(), |pr| pr.to_string());
            tracing::warn!(
                event = LogEvent::GithubCallFailed.as_str(),
                team = %team,
                task = %lead.task,
                pr = %pr_label,
                stage = stage.as_str(),
                "the stage checks are skipped: GitHub reported no merge commit"
            );
            return;
        };
        let key = (lead.task.clone(), stage, commit.clone());
        if self.watch.stage_runs.contains(&key) {
            return;
        }
        let Some(queue) = self.gate.clone() else {
            tracing::warn!(
                event = LogEvent::GateCannotStart.as_str(),
                team = %team,
                task = %lead.task,
                stage = stage.as_str(),
                "the stage checks are not queued: this daemon runs without a gate service"
            );
            return;
        };
        let Some(source) = self.stage_source(team, lead).await else {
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
            stage,
            commit: commit.clone(),
            checks,
            again,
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
                stage = stage.as_str(),
                "the stage checks are not queued"
            );
            return;
        }
        self.watch.stage_runs.insert(key);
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
        self.watch.stage_runs.remove(&(task.clone(), stage, commit.clone()));
        let records = match result {
            Ok(records) => records,
            Err(error) => {
                let pr_label = pr.map_or_else(|| "-".to_owned(), |pr| pr.to_string());
                tracing::warn!(
                    event = LogEvent::GateCannotStart.as_str(),
                    team = %team,
                    task = %task,
                    pr = %pr_label,
                    error = %error.message,
                    "a stage job did not finish"
                );
                return Ok(());
            }
        };
        if stage == StageName::BeforeTaskCloses {
            return self.acceptance_stage_answer_done(&team, &commit, &records).await;
        }
        if stage == StageName::AfterPrMerged {
            let Some(pr) = pr else {
                tracing::warn!(
                    event = LogEvent::GateCannotStart.as_str(),
                    team = %team,
                    task = %task,
                    "an after-merge stage had no pull request"
                );
                return Ok(());
            };
            return self.notify_stage_failures(&team, &task, pr, &records);
        }
        self.look_at(&team);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
