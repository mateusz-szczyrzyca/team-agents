//! The `[repo.stages] after_pr_merged` checks: queued on the gate service's stage lane right after a successful merge,
//! and the human told once for each failed or timed-out check.

use super::super::removal::checkout_of;
use super::publish::Site;
use super::security::SendBack;
use super::{AutopilotNotice, Lead, Owner, OwnerError, PublishError, Pulls};
use crate::daemon::gate::{StageCheckJob, StageJob, StageNotQueued};
use crate::daemon::merge::count;
use crate::daemon::owner::start::next_number;
use crate::daemon::owner::teams::Look;
use crate::daemon::owner::{Asked, QuestionOrigin};
use crate::daemon::pr::publisher_of_pr;
use agent_core::config::{AbsolutePath, StageName};
use agent_core::decide::round::RoundPolicy;
use agent_core::decide::security::answer_allows;
use agent_core::history::{HistoryEvent, Record};
use agent_core::ids::{ItemId, TaskId, TeamId};
use agent_core::log::LogEvent;
use agent_core::prompt::{AutopilotPrompt, Variables};
use agent_core::protocol::{Failure, FailureKind};
use agent_core::questions::{Entry, QuestionsFile};
use agent_core::review_findings::{Finding, Report, Severity};
use agent_core::state::{
    CommitId, Completion, IdleCause, ItemPhase, PrNumber, PullRequest, Review, ReviewOutcome, StageCheckOutcome,
    StageCheckRecord, StageQuestion, StageQuestionState, StopCause, Team, Timestamp,
};
use agent_core::status::{ReviewVerdict, TaskStatus};
use agent_runtime::history::Reader;
use agent_runtime::process::error_chain;
use agent_runtime::text_file::{ReplaceError, TextFileError, read_text_file, replace_text_file};
use std::collections::{HashMap, HashSet};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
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
    /// The pull request whose publication or merge started the stage.
    pr: PrNumber,
    /// The stage whose checks ran.
    stage: StageName,
    /// The commit the checks judged.
    commit: CommitId,
    /// The finished checks, or the failure of the stage job.
    result: Result<Vec<StageCheckRecord>, Failure>,
}

/// The file of the stage question in a task's records directory.
const STAGE_QUESTION_FILE: &str = "stage-question.json";

/// The permission bits of the stage question record.
const STAGE_QUESTION_MODE: u32 = 0o600;

/// The read bound of the stage question record.
const STAGE_QUESTION_LIMIT: usize = 256 * 1024;

/// How many bytes from the end of a failed check's log its finding reads.
const STAGE_LOG_TAIL_BYTES: u64 = 64 * 1024;

/// How many of the newest lines of a failed check's log the finding shows.
const STAGE_LOG_TAIL_LINES: usize = 30;

/// Why the stage question record could not be read or kept.
#[derive(Debug, thiserror::Error)]
pub(crate) enum StageQuestionError {
    /// The record file cannot be read.
    #[error("cannot read the stage question record {0:?}")]
    Read(PathBuf, #[source] TextFileError),
    /// The record file is not valid.
    #[error("cannot parse the stage question record {0:?}")]
    Parse(PathBuf, #[source] serde_json::Error),
    /// The record file cannot be written.
    #[error("cannot write the stage question record {0:?}")]
    Write(PathBuf, #[source] ReplaceError),
}

/// Reads at most the last [`STAGE_LOG_TAIL_LINES`] lines of the log at `path`, from at most its last
/// [`STAGE_LOG_TAIL_BYTES`] bytes; a cut start is marked.
async fn read_log_tail(path: &Path) -> std::io::Result<String> {
    use std::io::{Error, ErrorKind, SeekFrom};
    use tokio::io::{AsyncReadExt, AsyncSeekExt};
    let mut file = tokio::fs::File::open(path).await?;
    let len = file.metadata().await?.len();
    let read_len = len.min(STAGE_LOG_TAIL_BYTES);
    let size = usize::try_from(read_len).map_err(Error::other)?;
    let offset = i64::try_from(read_len).map_err(Error::other)?;
    file.seek(SeekFrom::End(-offset)).await?;
    let mut bytes = vec![0; size];
    file.read_exact(&mut bytes).await?;
    let text = String::from_utf8(bytes).map_err(|source| Error::new(ErrorKind::InvalidData, source))?;
    let truncated = read_len < len;
    let body = if truncated {
        text.split_once('\n').map_or(text.as_str(), |(_, rest)| rest)
    } else {
        text.as_str()
    };
    let mut lines: Vec<&str> = body.lines().rev().take(STAGE_LOG_TAIL_LINES).collect();
    lines.reverse();
    if truncated {
        lines.insert(0, "(earlier log lines omitted)");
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
    /// Loads the stage questions waiting for the human's answer after a restart.
    ///
    /// # Errors
    /// [`OwnerError`] when a stage question record cannot be read.
    pub(in crate::daemon::owner) async fn recover_stage_questions(&mut self) -> Result<(), OwnerError> {
        let teams: Vec<TeamId> = self.parts.state.teams().iter().map(|team| team.id().clone()).collect();
        for team in teams {
            let task = self.lead_of(&team)?.task;
            if let Some(question) = self.load_stage_question(&task).await? {
                self.watch.stage_questions.insert(task, question);
            }
        }
        Ok(())
    }

    /// The stage question record of `task`, if it has one.
    async fn load_stage_question(&self, task: &TaskId) -> Result<Option<StageQuestion>, OwnerError> {
        let path = self.parts.store.home().records_dir(task).join(STAGE_QUESTION_FILE);
        let Some(file) = read_text_file(&path, STAGE_QUESTION_LIMIT)
            .await
            .map_err(|source| StageQuestionError::Read(path.clone(), source))?
        else {
            return Ok(None);
        };
        serde_json::from_str(&file.text)
            .map(Some)
            .map_err(|source| StageQuestionError::Parse(path, source).into())
    }

    /// Keeps the stage question record of `task`.
    async fn save_stage_question(&self, task: &TaskId, question: &StageQuestion) -> Result<(), OwnerError> {
        let path = self.parts.store.home().records_dir(task).join(STAGE_QUESTION_FILE);
        let text = serde_json::to_string(question).map_err(|source| StageQuestionError::Parse(path.clone(), source))?;
        replace_text_file(&path, &text, STAGE_QUESTION_MODE)
            .await
            .map_err(|source| StageQuestionError::Write(path, source).into())
    }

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
        let Some(configured) = self.config_for_team(team).repo(&lead.repo) else {
            return;
        };
        let checks = configured.stages().checks(stage);
        if checks.is_empty() {
            return;
        }
        let Some(commit) = commit else {
            tracing::warn!(
                event = LogEvent::GithubCallFailed.as_str(),
                team = %team,
                task = %lead.task,
                pr = %pr,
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
    /// [`OwnerError`] when the check records or question cannot be kept.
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
        let checks = configured.stages().checks(StageName::AfterPrPublished);
        if checks.is_empty() {
            return Ok(true);
        }
        let tip = match async {
            let git = self.worktree_git(&lead.repo, &lead.task, &lead.agent)?;
            git.reviewed_tip(&pr.branch).await.map_err(PublishError::from)
        }
        .await
        {
            Ok(Some(tip)) => tip,
            Ok(None) => return Ok(false),
            Err(error) => {
                tracing::warn!(event = LogEvent::GitCallFailed.as_str(), team = %team, task = %lead.task, error = %error_chain(&error), "the approved tip of the pull request cannot be read for its after-publish checks");
                return Ok(false);
            }
        };
        let Ok(records) = self.parts.store.load_stage_records(&lead.task).await else {
            tracing::warn!(event = LogEvent::HistoryRecordIncomplete.as_str(), team = %team, task = %lead.task, "the stage records of the pull request cannot be read; its merge waits");
            return Ok(false);
        };
        let result_for = |name: &str| {
            records.iter().find(|record| {
                record.stage == StageName::AfterPrPublished && record.commit == tip && record.check.as_str() == name
            })
        };
        if checks.iter().any(|check| result_for(check.name().as_str()).is_none()) {
            self.start_stage(team, lead, pr.number, StageName::AfterPrPublished, Some(&tip))
                .await;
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
        if let Some(question) = self.watch.stage_questions.get(&lead.task)
            && question.tip == tip
        {
            return Ok(question.state == StageQuestionState::Allowed);
        }
        let site = Site { pulls, team, lead };
        self.send_back_stage_failures(&site, pr, items, &tip, &failed, look)
            .await?;
        Ok(false)
    }

    /// Renders the findings of the failed checks and sends them back, asking the human at the fix-pass limit.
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
        let (started, waiting) = self.send_back_stage_items(team, lead, pr, items, &report, false)?;
        if !started.is_empty() {
            look.changed = true;
            self.look_at(team);
            return Ok(());
        }
        if waiting {
            self.ask_stage_question(site, pr, items, tip, failed, &report).await?;
        }
        Ok(())
    }

    /// Sends the approved items `items` back to fix `report`; with `renew`, renews once at the fix-pass limit.
    fn send_back_stage_items(
        &mut self,
        team: &TeamId,
        lead: &Lead,
        pr: &PullRequest,
        items: &[ItemId],
        report: &Report,
        renew: bool,
    ) -> Result<(Vec<ItemId>, bool), OwnerError> {
        let (mut started, mut waiting) = (Vec::new(), false);
        for id in items {
            match self.send_back_for_stage(team, *id, lead, pr, report, renew)? {
                SendBack::Started => started.push(*id),
                SendBack::Limit | SendBack::NoMember => waiting = true,
            }
        }
        Ok((started, waiting))
    }

    /// Grants item `id` `passes` more fix passes after a refusal at the limit.
    fn renew_fix_passes(&mut self, team: &TeamId, id: ItemId, passes: u32) -> Result<(), OwnerError> {
        let mut team_mut = self.parts.state.team_mut(team).ok_or_else(|| lost_team(team))?;
        let mut item = team_mut.item_mut(id).ok_or_else(|| lost_item(team, id))?;
        if item.findings().is_none() {
            item.start_findings();
        }
        if let Some(context) = item.findings_mut().and_then(|ledger| ledger.verification_mut()) {
            context.extra_fix_passes = context.extra_fix_passes.saturating_add(passes);
        }
        Ok(())
    }

    /// Sends the approved item `id` back to fix `report` as a review of `lead`'s task by the stage.
    fn send_back_for_stage(
        &mut self,
        team: &TeamId,
        id: ItemId,
        lead: &Lead,
        pr: &PullRequest,
        report: &Report,
        renew: bool,
    ) -> Result<SendBack, OwnerError> {
        let now = Timestamp::now(&self.parts.clock)?;
        let (policy, extra, passes) = {
            let found = self.parts.state.team(team).ok_or_else(|| lost_team(team))?;
            let progress = found.item(id).ok_or_else(|| lost_item(team, id))?;
            let policy = RoundPolicy::new(found.merge(), self.parts.settings.config_for(found.repo()).review());
            let extra = progress
                .findings()
                .and_then(|ledger| ledger.verification())
                .map_or(0, |context| context.extra_fix_passes);
            (policy, extra, count(progress.review_requested_fix_passes()))
        };
        if passes >= policy.fix_passes.saturating_add(extra) {
            if !renew || policy.fix_passes == 0 {
                return Ok(SendBack::Limit);
            }
            self.renew_fix_passes(team, id, policy.fix_passes)?;
        }
        let Some((assignee, branch)) = self.fix_assignment(team, id, pr)? else {
            return Ok(SendBack::NoMember);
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
        Ok(SendBack::Started)
    }

    /// Writes the stage question for the human and waits for its answer.
    async fn ask_stage_question(
        &mut self,
        site: &Site<'_>,
        pr: &PullRequest,
        items: &[ItemId],
        tip: &CommitId,
        failed: &[StageCheckRecord],
        report: &Report,
    ) -> Result<(), OwnerError> {
        let (pulls, team, lead) = (site.pulls, site.team, site.lead);
        let now = Timestamp::now(&self.parts.clock)?;
        let task = lead.task.clone();
        let number = next_number(&self.member_mut(&task)?.1)
            .ok_or_else(|| OwnerError::QuestionNumbers { task: task.clone() })?;
        let checks = failed.iter().map(|r| r.check.as_str()).collect::<Vec<_>>().join(", ");
        let outcome = failed.first().map_or(StageCheckOutcome::Failed, |r| r.outcome);
        let findings = report
            .findings
            .iter()
            .map(|f| f.text.as_str())
            .collect::<Vec<_>>()
            .join("\n\n");
        let values = Variables::new()
            .with("task", task.as_str())?
            .with("pr", pr.number.to_string())?
            .with("head", tip.as_str())?
            .with("stage", StageName::AfterPrPublished.as_str())?
            .with("check", checks)?
            .with("outcome", outcome.as_str())?
            .with("findings", findings)?;
        let text = pulls.texts().render(AutopilotPrompt::StageQuestion, &values)?;
        self.write_question_rendered(&task, &text, number, now).await?;
        let question = StageQuestion {
            question: number,
            tip: tip.clone(),
            pr: pr.clone(),
            items: items.to_vec(),
            report: report.clone(),
            state: StageQuestionState::AskingHuman,
        };
        self.save_stage_question(&task, &question).await?;
        self.watch.stage_questions.insert(task.clone(), question);
        let located = self.locate(&task)?;
        let mut events = Vec::new();
        let (status, notice) = match self
            .ask(&task, &located, now, &mut events, QuestionOrigin::Harness)
            .await?
        {
            Asked::Recorded(notice) => (TaskStatus::Questions, notice),
            Asked::Unusable { notice, .. } => (TaskStatus::Failed, Some(notice)),
        };
        let current = self.member_mut(&task)?.1.status();
        if matches!(current, TaskStatus::Running | TaskStatus::Waiting | TaskStatus::Queued) {
            if current == TaskStatus::Queued {
                self.move_to(&task, team, TaskStatus::Running, &mut events)?;
            }
            self.move_to(&task, team, status, &mut events)?;
        }
        self.commit(&task, &located, now, events, notice).await
    }

    /// Answers the stage question `number` of `task`: `a` or `allow` allows the merge and any other answer refuses it.
    pub(in crate::daemon::owner) fn answer_stage_question(
        &mut self,
        task: &TaskId,
        number: NonZeroU32,
        file: &QuestionsFile,
    ) -> Option<(TaskStatus, Option<IdleCause>)> {
        let question = self.watch.stage_questions.get_mut(task)?;
        if question.question != number {
            return None;
        }
        if answer_allows(file.entries().first().and_then(Entry::verdict)) {
            question.state = StageQuestionState::Allowed;
            Some((TaskStatus::Stopped, Some(IdleCause::Stopped(StopCause::Human))))
        } else {
            question.state = StageQuestionState::Refused;
            Some((TaskStatus::Queued, None))
        }
    }

    /// Saves the human's answer and, when refused, sends the question's items back to fix its findings; a refusal at
    /// the fix-pass limit renews the allowance once.
    ///
    /// # Errors
    /// [`OwnerError`] when the record or state cannot be saved.
    pub(in crate::daemon::owner) async fn settle_stage_question(
        &mut self,
        team: &TeamId,
        task: &TaskId,
        number: NonZeroU32,
    ) -> Result<(), OwnerError> {
        let Some(question) = self.watch.stage_questions.get(task).cloned() else {
            return Ok(());
        };
        if question.question != number || question.state == StageQuestionState::AskingHuman {
            return Ok(());
        }
        self.save_stage_question(task, &question).await?;
        if question.state == StageQuestionState::Allowed {
            return Ok(());
        }
        let lead = self.lead_of(team)?;
        let (started, _) =
            self.send_back_stage_items(team, &lead, &question.pr, &question.items, &question.report, true)?;
        if started.is_empty() {
            tracing::warn!(event = LogEvent::ItemPhaseChanged.as_str(), team = %team, task = %task, "a refused stage check cannot start a fix pass");
            return Ok(());
        }
        self.finish_look(
            team,
            Look {
                changed: true,
                ..Look::default()
            },
        )
        .await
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
        let StageAnswer {
            task,
            team,
            pr,
            stage,
            commit,
            result,
        } = answer;
        self.watch.stage_runs.remove(&(task.clone(), stage, commit));
        let records = match result {
            Ok(records) => records,
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::GateCannotStart.as_str(),
                    team = %team,
                    task = %task,
                    pr = %pr,
                    error = %error.message,
                    "a stage job did not finish"
                );
                return Ok(());
            }
        };
        if stage == StageName::AfterPrMerged {
            return self.notify_stage_failures(&team, &task, pr, &records);
        }
        self.look_at(&team);
        Ok(())
    }
}
