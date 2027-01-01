//! The merge: reading an approved pull request, merging it in autopilot, telling the human what the team does not do by
//! itself, and completing the items of a pull request that is merged.

use super::waiting::{WaitingStep, finished_member};
use std::collections::{BTreeMap, HashMap};

use agent_core::config::{PublicationMode, RepoName};
use agent_core::decide::description_items::items_named_in_description;
use agent_core::decide::merge_queue::{QueueCandidate, next_in_repository};
use agent_core::decide::merge_refusal::{AfterRefusal, ConflictBudget, Refusal, after_refusal};
use agent_core::decide::merged_pull::{MergedStep, PullSeen, merged_step};
use agent_core::history::HistoryEvent;
use agent_core::ids::{ItemId, RoundId, TeamId};
use agent_core::log::LogEvent;
use agent_core::prompt::Variables;
use agent_core::protocol::EventKind;
use agent_core::state::{
    CommitId, Completion, ItemMut, ItemPhase, MergeConflict, MergeReceipt, PrNumber, PullRequest, ReviewOutcome,
    RoundEnd, RunEnd, Timestamp,
};
use agent_core::status::RunOutcome;
use agent_runtime::git::{GitError, Revision};
use agent_runtime::github::{
    GitHub, GitHubError, MergeMethod, MergeRefusalKind, MergeRequest, PullState, merge_refusal_kind,
};
use agent_runtime::process::error_chain;

use super::super::teams::{Look, Outbound};
use crate::daemon::merge::items_of;
use crate::daemon::pr::publisher_of_pr;
use crate::daemon::team::{BusJob, notice_for};

use super::super::{Owner, OwnerError};
use super::conflicts::ConflictStep;
use super::publish::Site;
use super::stages::IntegrationReady;
use super::{Announcement, AutopilotNotice, Lead, PublishError, Pulls};

/// How long an approved pull request that waits (for the human, or for a merge that failed) is left alone between two
/// looks at it.
pub(super) const POLL_EVERY: time::Duration = time::Duration::seconds(30);

/// How many times in a row GitHub may refuse a merge with "Head branch was modified" before the human is told.
const HEAD_MOVED_RETRIES: u32 = 3;

/// What the human is told about a pull request.
#[derive(Clone, Copy)]
enum Telling<'a> {
    /// It was closed without being merged.
    Closed,
    /// It is approved and the team does not merge by itself.
    Approved,
    /// GitHub refused to merge it, for this reason.
    MergeFailed(&'a str),
}

/// How an item's pull request was merged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CompleteMethod<'a> {
    /// Merged through regular approval.
    Approved(Option<&'a MergeReceipt>),
    /// Merged on GitHub outside regular flow.
    MergedByHuman(&'a MergeReceipt),
}

/// The pull request the human is told about, where it is, and when.
#[derive(Clone, Copy)]
struct About<'a> {
    /// The autopilot, the team and its lead.
    site: Site<'a>,
    /// The pull request.
    pr: &'a PullRequest,
    /// Its address in the browser.
    url: &'a str,
    /// When.
    now: Timestamp,
}

/// What was found of an approved pull request.
pub(super) enum Merge {
    /// It is merged, by the harness or by someone else; the merge commit when GitHub reports it.
    Merged {
        /// The final head of the pull request that was merged.
        head: CommitId,
        /// The merge commit sha, if reported by GitHub.
        commit: Option<CommitId>,
        /// The address of the pull request on GitHub.
        url: String,
    },
    /// It is not merged and is left as it is for now.
    Waits,
    /// GitHub refused it for a conflict and the lead merges the base, or the human is asked (`step`). `head` is the head
    /// the refusal was for.
    Conflict {
        /// What the daemon starts on the items of the pull request.
        step: ConflictStep,
        /// The head GitHub refused to merge.
        head: CommitId,
    },
}

/// Tells that no task of the crew publishes the branch of `pr`: the pull request is skipped, not given to the lead.
pub(super) fn warn_without_publisher(team: &TeamId, pr: &PullRequest) {
    tracing::warn!(
        event = LogEvent::PublishSkipped.as_str(),
        team = %team,
        pr = %pr.number,
        branch = %pr.branch,
        "no task of the team publishes the branch of this pull request: it is left alone"
    );
}

impl Owner {
    /// The publisher [`Lead`] view for `pr` of `team_id`, or `None` when no task of the crew publishes its branch: the
    /// pull request is then left alone and the warning says so.
    ///
    /// # Errors
    /// [`OwnerError::LostTeam`] when `team_id` is not in the state, and what [`Owner::publisher_of`] returns.
    pub(super) fn pr_publisher(&self, team_id: &TeamId, pr: &PullRequest) -> Result<Option<Lead>, OwnerError> {
        let team = self
            .parts
            .state
            .team(team_id)
            .ok_or_else(|| OwnerError::LostTeam { team: team_id.clone() })?;
        let Some(task) = publisher_of_pr(team, pr) else {
            warn_without_publisher(team_id, pr);
            return Ok(None);
        };
        self.publisher_of(team_id, &task).map(Some)
    }

    /// Freezes the per-repository merge selection for one daemon look. A pull request that waits for the human or for a
    /// conflict pass of its holder does not hold the queue: the next one of its repository takes its turn meanwhile.
    pub(in crate::daemon::owner) fn refresh_merge_queue(&mut self) {
        let mut repositories: BTreeMap<RepoName, Vec<QueueCandidate>> = BTreeMap::new();
        for team in self.parts.state.teams() {
            if team.publication() != PublicationMode::PerItem {
                continue;
            }
            for (pr, items) in self.approved_pull_requests(team.id()) {
                if self.in_merge_conflict(team.id(), &items) || self.asking_human_for_conflict(team.id(), pr.number) {
                    continue;
                }
                let mut approved_at = None;
                for id in items {
                    if let Some(item) = team.item(id)
                        && let ItemPhase::Approved { reviews, .. } = item.phase()
                    {
                        for review in reviews {
                            if let ReviewOutcome::Submitted { at: submitted, .. } = review.outcome {
                                approved_at = approved_at.max(Some(submitted));
                            }
                        }
                    }
                }
                repositories
                    .entry(team.repo().clone())
                    .or_default()
                    .push(QueueCandidate {
                        pr: pr.number,
                        approved_at,
                    });
            }
        }
        let next: HashMap<RepoName, PrNumber> = repositories
            .iter()
            .filter_map(|(repo, candidates)| next_in_repository(candidates).map(|pr| (repo.clone(), pr)))
            .collect();
        for (repo, pr) in &next {
            // Only a change of the choice is news: a pull request that waits for its gate or its review stays the
            // choice for many looks, and each look would otherwise add a record to the history.
            if self.watch.merge_queue.get(repo) == Some(pr) {
                continue;
            }
            let waiting = repositories
                .get(repo)
                .map_or(0, |candidates| candidates.len().saturating_sub(1));
            tracing::info!(event = LogEvent::MergeQueueNext.as_str(), repo = %repo, pr = %pr, waiting,
                "selected the next approved per-item pull request");
        }
        self.watch.merge_queue = next;
    }

    /// Whether a fixing item's pull request is still at the head its reviewers approved: a fix that moved it waits for
    /// its review. Items that are not fixing pass.
    ///
    /// # Errors
    /// [`OwnerError`] when the head of the pull request cannot be read.
    async fn fixing_head_reviewed(
        &mut self,
        team_id: &TeamId,
        items: &[ItemId],
        publisher: &Lead,
        pr: &PullRequest,
    ) -> Result<bool, OwnerError> {
        let fixing = self
            .parts
            .state
            .team(team_id)
            .and_then(|team| items.first().and_then(|id| team.item(*id)))
            .filter(|item| matches!(item.phase(), ItemPhase::Fixing { .. }))
            .cloned();
        let Some(item) = fixing else {
            return Ok(true);
        };
        let place = self.place_of(team_id, items);
        let git = self.worktree_git(&publisher.repo, &publisher.task, &publisher.agent);
        let Some(head) = self
            .head_of(&place, team_id, WaitingStep::ReadMergeHead, Some(pr.number), git)
            .await?
        else {
            return Ok(false);
        };
        let Some(reviewed) = item
            .findings()
            .and_then(|ledger| ledger.verification())
            .and_then(|context| context.reviewed_head.clone())
        else {
            return Ok(false);
        };
        if reviewed == head {
            return Ok(true);
        }
        // The harness's own clean merge of the base moves the head of a per-item pull request away from the head its
        // reviewers saw without a change of the holder's: the approval stands, as for an approved item.
        let per_item = self
            .parts
            .state
            .team(team_id)
            .is_some_and(|team| team.publication() == PublicationMode::PerItem);
        if !per_item {
            return Ok(false);
        }
        match self.only_base_merges_since(publisher, pr, reviewed).await {
            Ok(only_base_merges) => Ok(only_base_merges),
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::GitCallFailed.as_str(),
                    team = %team_id,
                    pr = %pr.number,
                    reason = %error_chain(&error),
                    "the commits after the review of a fixing pull request cannot be read: it is looked at again in a while"
                );
                Ok(false)
            }
        }
    }

    /// Whether every item has a security verdict permitting this reviewed tip to merge.
    pub(super) fn security_merge_ready(&self, team: &TeamId, items: &[ItemId], tip: &CommitId) -> bool {
        use agent_core::decide::security::{SecurityStep, current_check, next};
        let check = self.config_for_team(team).security().check();
        items.iter().all(|id| {
            self.parts
                .state
                .team(team)
                .and_then(|team| team.item(*id))
                .is_some_and(|item| {
                    let current = current_check(item.security.as_ref(), item.fix_passes().len());
                    matches!(
                        next(check, true, tip, current),
                        SecurityStep::NotAsked | SecurityStep::Merge
                    )
                })
        })
    }

    /// Holds the merge when the reviewed tip or its security verdict is unavailable.
    pub(super) async fn security_allows_merge(
        &self,
        team: &TeamId,
        publisher: &Lead,
        pr: &PullRequest,
        items: &[ItemId],
    ) -> bool {
        if self.config_for_team(team).security().check() == agent_core::config::SecurityCheck::Off {
            return true;
        }
        let reviewed = async {
            let git = self.worktree_git(&publisher.repo, &publisher.task, &publisher.agent)?;
            git.reviewed_tip(&pr.branch).await.map_err(PublishError::from)
        }
        .await;
        match reviewed {
            Ok(Some(tip)) => self.security_merge_ready(team, items, &tip),
            Ok(None) => false,
            Err(error) => {
                tracing::warn!(event = LogEvent::GitCallFailed.as_str(), team = %team,
                    error = %error_chain(&error), "cannot read the security check's reviewed tip; merge waits");
                false
            }
        }
    }

    /// Merges approved pull requests and completes their items.
    #[expect(clippy::too_many_lines, reason = "the merge steps run in order")]
    pub(super) async fn merge_approved(
        &mut self,
        pulls: &Pulls,
        team_id: &TeamId,
        look: &mut Look,
    ) -> Result<(), OwnerError> {
        let approved = self.approved_pull_requests(team_id);
        if approved.is_empty() {
            return Ok(());
        }
        for (pr, items) in approved {
            if let Some(team) = self.parts.state.team(team_id)
                && team.publication() == PublicationMode::PerItem
                && self.watch.merge_queue.get(team.repo()) != Some(&pr.number)
            {
                continue;
            }
            if self.in_merge_conflict(team_id, &items) {
                continue;
            }
            let Some(publisher) = self.pr_publisher(team_id, &pr)? else {
                continue;
            };
            if !self.security_allows_merge(team_id, &publisher, &pr, &items).await
                || !self
                    .after_pr_published_ready(pulls, team_id, &publisher, &pr, &items, look)
                    .await?
            {
                continue;
            }
            if !self.fixing_head_reviewed(team_id, &items, &publisher, &pr).await? {
                continue;
            }
            let now = Timestamp::now(&self.parts.clock)?;
            if !self.due(team_id, &pr, now) {
                continue;
            }
            let gated = if self
                .parts
                .state
                .team(team_id)
                .is_some_and(|team| team.publication() == PublicationMode::PerItem)
            {
                match self
                    .base_ready_for_merge(team_id, pulls, &publisher, &pr, &items, now, look)
                    .await?
                {
                    Some(head) => Some(head),
                    None => continue,
                }
            } else {
                // An integration team merges the approved head its checks before merging passed on, when it has them.
                match self
                    .approved_tip_ready_to_merge(pulls, team_id, &publisher, &pr, &items, look)
                    .await?
                {
                    IntegrationReady::Waits => continue,
                    IntegrationReady::Unchecked => None,
                    IntegrationReady::Checked(tip) => Some(tip),
                }
            };
            let site = Site {
                pulls,
                team: team_id,
                lead: &publisher,
            };
            match self.try_merge(site, &pr, now, gated.as_ref()).await {
                Ok(Merge::Merged { head, commit, url }) => {
                    let receipt = MergeReceipt {
                        pr: pr.clone(),
                        head,
                        commit: commit.clone(),
                    };
                    self.parts.state.escalations_mut().clear_asleep_wakes(team_id);
                    self.save().await?;
                    self.watch.polled.remove(&(team_id.clone(), pr.number));
                    self.forget_conflict_base(team_id, pr.number);
                    self.forget_base_tip(&publisher.repo);
                    self.record_event_at(
                        now,
                        team_id,
                        self.rounds_of_items(team_id, &items),
                        HistoryEvent::PullMerged {
                            pr: pr.number,
                            commit: commit.clone(),
                        },
                    );
                    self.complete(
                        &About {
                            site,
                            pr: &pr,
                            url: &url,
                            now,
                        },
                        &items,
                        look,
                        Some(&receipt),
                    )
                    .await?;
                    self.start_after_pr_merged_stage(team_id, &publisher, pr.number, commit.as_ref())
                        .await;
                }
                Ok(Merge::Waits) => {
                    // Retry and refusal state changes are saved immediately when their escalations change.
                }
                Ok(Merge::Conflict { step, head }) => {
                    self.start_merge_conflict(team_id, &items, step, &head, now, look)
                        .await?;
                }
                Err(error) => {
                    tracing::warn!(
                        event = LogEvent::GithubCallFailed.as_str(),
                        team = %team_id,
                        pr = %pr.number,
                        error = %error_chain(&error),
                        "an approved pull request cannot be merged: it is looked at again in a while"
                    );
                }
            }
        }
        Ok(())
    }

    /// Completes items whose pull request was merged on GitHub while in review or fixing.
    pub(super) async fn complete_merged_elsewhere(
        &mut self,
        pulls: &Pulls,
        team_id: &TeamId,
        look: &mut Look,
    ) -> Result<(), OwnerError> {
        let pending = self.review_or_fixing_pull_requests(team_id);
        if pending.is_empty() {
            return Ok(());
        }
        let lead = self.lead_of(team_id)?;
        for (pr, items) in pending {
            let now = Timestamp::now(&self.parts.clock)?;
            if !self.merged_due(team_id, &pr, now) {
                continue;
            }
            let git = match self.worktree_git(&lead.repo, &lead.task, &lead.agent) {
                Ok(git) => git,
                Err(error) => {
                    tracing::warn!(
                        event = LogEvent::GitCallFailed.as_str(),
                        team = %team_id,
                        error = %error_chain(&error),
                        "the base branch cannot be read for pull request check: it is looked at again in a while"
                    );
                    continue;
                }
            };
            let github = match self.github_for(pulls, &lead.repo, &git).await {
                Ok(github) => github,
                Err(error) => {
                    tracing::warn!(
                        event = LogEvent::GithubCallFailed.as_str(),
                        team = %team_id,
                        pr = %pr.number,
                        error = %error_chain(&error),
                        "github client cannot be built to check pull request: it is looked at again in a while"
                    );
                    continue;
                }
            };
            let remote = match github.get_pull_request(pr.number).await {
                Ok(remote) => remote,
                Err(error) => {
                    tracing::warn!(
                        event = LogEvent::GithubCallFailed.as_str(),
                        team = %team_id,
                        pr = %pr.number,
                        error = %error_chain(&error),
                        "a pull request cannot be read: it is looked at again in a while"
                    );
                    continue;
                }
            };
            let seen = self.observe_pull_state(team_id, pr.number, remote.state);
            let to_complete: Vec<ItemId> = items
                .iter()
                .copied()
                .filter(|id| {
                    self.parts
                        .state
                        .team(team_id)
                        .and_then(|team| team.item(*id))
                        .is_some_and(|item| merged_step(item.phase(), seen) == MergedStep::Complete)
                })
                .collect();
            if to_complete.is_empty() {
                continue;
            }
            self.watch.merged_polled.remove(&(team_id.clone(), pr.number));
            self.forget_conflict_base(team_id, pr.number);
            self.forget_base_tip(&lead.repo);
            let receipt = MergeReceipt {
                pr: pr.clone(),
                head: remote.head.clone(),
                commit: remote.merge_commit_sha.clone(),
            };
            self.record_event_at(
                now,
                team_id,
                self.rounds_of_items(team_id, &to_complete),
                HistoryEvent::PullMerged {
                    pr: pr.number,
                    commit: remote.merge_commit_sha,
                },
            );
            self.complete_with(
                &About {
                    site: Site {
                        pulls,
                        team: team_id,
                        lead: &lead,
                    },
                    pr: &pr,
                    url: &remote.url,
                    now,
                },
                &to_complete,
                look,
                CompleteMethod::MergedByHuman(&receipt),
            )
            .await?;
        }
        Ok(())
    }

    /// Classifies a remote observation and ends a closed PR's retained conflict cycle.
    fn observe_pull_state(&mut self, team: &TeamId, pr: PrNumber, state: PullState) -> PullSeen {
        match state {
            PullState::Open => PullSeen::Open,
            PullState::Merged => PullSeen::Merged,
            PullState::Closed => {
                self.forget_conflict_base(team, pr);
                PullSeen::Closed
            }
        }
    }

    /// Pull requests of `team` whose items are in review or fixing, with their items.
    pub(super) fn review_or_fixing_pull_requests(&self, team: &TeamId) -> Vec<(PullRequest, Vec<ItemId>)> {
        let mut found: Vec<(PullRequest, Vec<ItemId>)> = Vec::new();
        let Some(team) = self.parts.state.team(team) else {
            return found;
        };
        for progress in team.items() {
            let pr = match progress.phase() {
                ItemPhase::InReview { pr, .. } | ItemPhase::Fixing { pr, .. } => pr,
                ItemPhase::Pending
                | ItemPhase::InProgress { .. }
                | ItemPhase::Approved { .. }
                | ItemPhase::Done { .. } => continue,
            };
            if found.iter().all(|(known, _)| known.number != pr.number) {
                found.push((pr.clone(), items_of(team, pr.number)));
            }
        }
        found
    }

    /// Whether pull request `pr` is checked on GitHub for merges elsewhere now: once in [`POLL_EVERY`].
    pub(super) fn merged_due(&mut self, team: &TeamId, pr: &PullRequest, now: Timestamp) -> bool {
        let key = (team.clone(), pr.number);
        let waiting = self
            .watch
            .merged_polled
            .get(&key)
            .is_some_and(|last| last.as_utc().saturating_add(POLL_EVERY) > now.as_utc());
        if waiting {
            return false;
        }
        self.watch.merged_polled.insert(key, now);
        true
    }

    /// The approved pull requests of `team`, with their items.
    pub(super) fn approved_pull_requests(&self, team: &TeamId) -> Vec<(PullRequest, Vec<ItemId>)> {
        let mut found: Vec<(PullRequest, Vec<ItemId>)> = Vec::new();
        let Some(team) = self.parts.state.team(team) else {
            return found;
        };
        for progress in team.items() {
            let pr = match progress.phase() {
                ItemPhase::Approved { pr, .. } => pr,
                ItemPhase::Fixing { pr, .. }
                    if progress.findings().is_some_and(|ledger| {
                        std::num::NonZeroU32::new(crate::daemon::merge::count(progress.fix_passes().len())).is_some_and(
                            |pass| {
                                agent_core::decide::opinion::after_opinions(
                                    ledger,
                                    pass,
                                    &ledger.fixed_answers(pass),
                                    agent_core::decide::opinion::Tip::Unchanged,
                                ) == agent_core::decide::opinion::Next::DecideUnchanged
                            },
                        )
                    }) =>
                {
                    pr
                }
                ItemPhase::Pending
                | ItemPhase::InProgress { .. }
                | ItemPhase::InReview { .. }
                | ItemPhase::Fixing { .. }
                | ItemPhase::Done { .. } => continue,
            };
            if found.iter().all(|(known, _)| known.number != pr.number) {
                // The items of a pull request move together: all of them are approved.
                found.push((pr.clone(), items_of(team, pr.number)));
            }
        }
        found
    }

    /// Whether the approved pull request `pr` is looked at now: the first time at once, then once in [`POLL_EVERY`].
    pub(super) fn due(&mut self, team: &TeamId, pr: &PullRequest, now: Timestamp) -> bool {
        let key = (team.clone(), pr.number);
        let waiting = self
            .watch
            .polled
            .get(&key)
            .is_some_and(|last| last.as_utc().saturating_add(POLL_EVERY) > now.as_utc());
        if waiting {
            return false;
        }
        self.watch.polled.insert(key, now);
        true
    }

    /// Merges `pr` when it is open and the team merges by itself; tells the human what the team does not do by itself:
    /// a pull request that is approved and left to them, one that GitHub refuses to merge, one that was closed.
    pub(super) async fn try_merge(
        &mut self,
        site: Site<'_>,
        pr: &PullRequest,
        now: Timestamp,
        gated: Option<&CommitId>,
    ) -> Result<Merge, PublishError> {
        let Site { pulls, lead, .. } = site;
        let git = self.worktree_git(&lead.repo, &lead.task, &lead.agent)?;
        let github = self.github_for(pulls, &lead.repo, &git).await?;
        let remote = github.get_pull_request(pr.number).await?;
        let about = About {
            site,
            pr,
            url: &remote.url,
            now,
        };
        match remote.state {
            PullState::Merged => Ok(Merge::Merged {
                head: remote.head,
                commit: remote.merge_commit_sha,
                url: remote.url,
            }),
            PullState::Closed => {
                let team = site.team;
                self.forget_conflict_base(team, pr.number);
                let items = self
                    .parts
                    .state
                    .team(team)
                    .map_or_else(Vec::new, |found| items_of(found, pr.number));
                self.record_event(
                    team,
                    self.rounds_of_items(team, &items),
                    HistoryEvent::PullClosed { pr: pr.number },
                );
                self.tell_about(&about, Telling::Closed);
                Ok(Merge::Waits)
            }
            PullState::Open => {
                // A pull request whose checks passed is merged at the head they passed on, whatever head GitHub has now:
                // a head pushed since is refused by GitHub or waits for the next look, and is checked then.
                let head = gated.unwrap_or(&remote.head);
                let method = self.parts.state.team(site.team).map_or(
                    agent_core::config::MergeMethod::Merge,
                    agent_core::state::Team::merge_method,
                );
                let (method, commit_title) = match method {
                    agent_core::config::MergeMethod::Merge => (MergeMethod::Merge, None),
                    agent_core::config::MergeMethod::Squash => {
                        (MergeMethod::Squash, Some(format!("{} (#{})", remote.title, pr.number)))
                    }
                };
                let request = MergeRequest {
                    method,
                    expected_head: head.clone(),
                    commit_title,
                    commit_message: None,
                };
                self.merge_open(&github, &about, &request, gated.is_some()).await
            }
        }
    }

    /// Merges `about.pr` at the requested head in autopilot; with `--no-merge` the human is told it is approved,
    /// and a merge GitHub refused before is not tried again.
    async fn merge_open(
        &mut self,
        github: &GitHub,
        about: &About<'_>,
        request: &MergeRequest,
        gated: bool,
    ) -> Result<Merge, PublishError> {
        let head = &request.expected_head;
        let (team, pr) = (about.site.team, about.pr);
        let autopilot = self
            .parts
            .state
            .team(team)
            .is_some_and(|found| found.merge() == agent_core::state::MergeMode::Autopilot);
        if !autopilot {
            self.tell_about(about, Telling::Approved);
            return Ok(Merge::Waits);
        }
        let key = (team.clone(), pr.number);
        if self.parts.state.escalations().is_refused(team, pr.number) || self.asking_human_for_conflict(team, pr.number)
        {
            return Ok(Merge::Waits);
        }
        if self.has_unanswered_investigation(team, pr.number, head) {
            return Ok(Merge::Waits);
        }
        // The checkpoint of the approval is in the history before the pull request is merged.
        self.flush_checkpoints().await;
        match github.merge_pull_request(pr.number, request).await {
            Ok(merged) => {
                self.parts.state.escalations_mut().clear_head_moved(team, pr.number);
                Ok(Merge::Merged {
                    head: request.expected_head.clone(),
                    commit: Some(merged.commit),
                    url: about.url.to_string(),
                })
            }
            Err(error) => match merge_refusal_kind(&error) {
                // A busy or failing GitHub is tried again in a while; it refuses nothing.
                None => Err(error.into()),
                Some(kind) => {
                    if kind == MergeRefusalKind::HeadMoved && gated {
                        // The head that was gated is not the head GitHub has: nothing is retried blindly, the next look
                        // reads the branch, the base and the gate again.
                        agent_runtime::history::log_decision(
                            "after_refusal",
                            &format!("pr={}, refusal=HeadMoved, gated={head}", pr.number),
                            "BackToGate",
                        );
                        return Ok(Merge::Waits);
                    }
                    if kind == MergeRefusalKind::HeadMoved && self.retry_head_moved(&key, pr.number) {
                        self.save().await?;
                        return Ok(Merge::Waits);
                    }
                    self.decide_merge_refusal(about, head, kind, &key, &error).await
                }
            },
        }
    }

    /// Whether an open conflict investigation for `head` is still unanswered for any item of PR `number`.
    fn has_unanswered_investigation(&self, team: &TeamId, number: PrNumber, head: &CommitId) -> bool {
        self.parts.state.team(team).is_some_and(|found| {
            items_of(found, number).iter().any(|id| {
                found.item(*id).is_some_and(|item| {
                    item.conflict_investigation()
                        .is_some_and(|record| &record.head == head && !record.answered)
                        && item.merge_conflict().is_none()
                })
            })
        })
    }

    /// Whether GitHub's `HeadMoved` refusal of `key` should be retried without telling the human.
    fn retry_head_moved(&mut self, key: &(TeamId, PrNumber), pr_number: PrNumber) -> bool {
        let retries = self
            .parts
            .state
            .escalations_mut()
            .count_head_moved(key.0.clone(), key.1);
        if retries < HEAD_MOVED_RETRIES {
            agent_runtime::history::log_decision(
                "after_refusal",
                &format!("pr={pr_number}, refusal=HeadMoved, retry={retries}"),
                "Retry",
            );
            true
        } else {
            false
        }
    }

    /// Decides what happens after GitHub refused to merge the pull request.
    async fn decide_merge_refusal(
        &mut self,
        about: &About<'_>,
        head: &CommitId,
        kind: MergeRefusalKind,
        key: &(TeamId, PrNumber),
        error: &GitHubError,
    ) -> Result<Merge, PublishError> {
        let (team, pr) = (about.site.team, about.pr);
        let budget = self.conflict_budget(team, pr.number);
        let refusal = match kind {
            MergeRefusalKind::Conflict => Refusal::Conflict,
            MergeRefusalKind::Other | MergeRefusalKind::HeadMoved => Refusal::Other,
        };
        let filed_for_head = self.parts.state.team(team).is_some_and(|found| {
            items_of(found, pr.number).iter().any(|id| {
                found
                    .item(*id)
                    .and_then(agent_core::state::ItemProgress::conflict_investigation)
                    .is_some_and(|record| &record.head == head)
            })
        });
        let decided = after_refusal(
            refusal,
            budget,
            agent_core::decide::merge_refusal::InvestigatorPass {
                enabled: self.config_for_team(team).merge().investigator_pass,
                filed_for_head,
            },
        );
        agent_runtime::history::log_decision(
            "after_refusal",
            &format!("pr={}, refusal={refusal:?}, budget={budget:?}", pr.number),
            &format!("{decided:?}"),
        );
        match decided {
            AfterRefusal::TellHuman => {
                self.parts.state.escalations_mut().refuse_merge(key.0.clone(), key.1);
                self.tell_about(about, Telling::MergeFailed(&error_chain(error)));
                self.save().await?;
                Ok(Merge::Waits)
            }
            after @ (AfterRefusal::LeadMergesBase | AfterRefusal::AskHuman | AfterRefusal::AskInvestigator) => {
                Ok(Merge::Conflict {
                    step: match after {
                        AfterRefusal::AskHuman => ConflictStep::AskHuman,
                        AfterRefusal::AskInvestigator => ConflictStep::AskInvestigator {
                            url: about.url.to_owned(),
                        },
                        AfterRefusal::LeadMergesBase | AfterRefusal::TellHuman => ConflictStep::MergeBase,
                    },
                    head: head.clone(),
                })
            }
        }
    }

    /// The conflict passes of the items of the pull request `number` of `team`: the passes spent and the configured limit.
    pub(super) fn conflict_budget(&self, team: &TeamId, number: PrNumber) -> ConflictBudget {
        let spent = self
            .parts
            .state
            .team(team)
            .and_then(|found| items_of(found, number).first().and_then(|id| found.item(*id)))
            .map_or(0, agent_core::state::ItemProgress::merge_passes);
        ConflictBudget {
            spent,
            limit: self.config_for_team(team).merge().conflict_passes,
        }
    }

    /// Whether one of `items` is in a merge conflict pass: its approved pull request is not merged while the lead works.
    pub(super) fn in_merge_conflict(&self, team: &TeamId, items: &[ItemId]) -> bool {
        self.parts.state.team(team).is_some_and(|found| {
            items.iter().any(|id| {
                found
                    .item(*id)
                    .is_some_and(|item| matches!(item.merge_conflict(), Some(MergeConflict::MergingBase { .. })))
            })
        })
    }

    /// Whether an item of pull request `number` of `team` is waiting on the human for a merge conflict.
    fn asking_human_for_conflict(&self, team: &TeamId, number: PrNumber) -> bool {
        self.parts.state.team(team).is_some_and(|found| {
            items_of(found, number).into_iter().any(|id| {
                found
                    .item(id)
                    .is_some_and(|item| matches!(item.merge_conflict(), Some(MergeConflict::AskingHuman { .. })))
            })
        })
    }

    /// Tells the human `telling` about a pull request, once.
    fn tell_about(&mut self, about: &About<'_>, telling: Telling<'_>) {
        let About { site, pr, url, now } = *about;
        let (team, number) = (site.team.clone(), pr.number);
        let (announcement, notice) = match telling {
            Telling::Closed => (Announcement::Closed { team, pr: number }, AutopilotNotice::Closed),
            Telling::Approved => (Announcement::Approved { team, pr: number }, AutopilotNotice::Approved),
            Telling::MergeFailed(_) => (
                Announcement::MergeFailed { team, pr: number },
                AutopilotNotice::MergeFailed,
            ),
        };
        let values = Variables::new()
            .with("team", site.team.as_str())
            .and_then(|values| values.with("pr", number.to_string()))
            .and_then(|values| values.with("url", url))
            .and_then(|values| match telling {
                Telling::Closed => Ok(values),
                Telling::Approved => values.with("repo", site.lead.repo.as_str()),
                Telling::MergeFailed(reason) => values.with("reason", reason),
            });
        self.announce(site.pulls, site.lead, announcement, notice, values, now);
    }

    /// Completes the items of the merged pull request `pr`; the checkout learns what the merge made of the base branch, so
    /// that the next item builds on it.
    async fn complete(
        &mut self,
        about: &About<'_>,
        items: &[ItemId],
        look: &mut Look,
        receipt: Option<&MergeReceipt>,
    ) -> Result<(), OwnerError> {
        self.complete_with(about, items, look, CompleteMethod::Approved(receipt))
            .await
    }

    /// Completes one item and retains evidence before its round can reset a split parent.
    fn complete_item_phase<'a>(
        item: &mut ItemMut<'_>,
        about: &About<'_>,
        id: ItemId,
        method: CompleteMethod<'a>,
    ) -> Result<Option<&'a MergeReceipt>, OwnerError> {
        let About { site, pr, now, .. } = *about;
        let completion = match method {
            CompleteMethod::MergedByHuman(_) => item.complete_merged_by_human(pr, now),
            CompleteMethod::Approved(_) => {
                if matches!(item.phase(), ItemPhase::Fixing { .. }) {
                    let head = item
                        .findings()
                        .and_then(|ledger| ledger.verification())
                        .and_then(|context| context.reviewed_head.as_ref())
                        .cloned()
                        .ok_or_else(|| OwnerError::LostItem {
                            team: site.team.clone(),
                            item: id,
                        })?;
                    item.complete_unconfirmed(&head, now)
                } else {
                    item.advance(ItemPhase::Done {
                        completion: Completion::Merged {
                            pr: pr.clone(),
                            at: now,
                            merged_head: None,
                            merge_commit: None,
                        },
                    })
                }
            }
        };
        let receipt = match method {
            CompleteMethod::Approved(receipt) => receipt,
            CompleteMethod::MergedByHuman(receipt) => Some(receipt),
        };
        completion
            .and_then(|()| match receipt {
                Some(receipt) => item.record_merge(&receipt.head, receipt.commit.as_ref()),
                None => Ok(()),
            })
            .map_err(|source| OwnerError::Item {
                team: site.team.clone(),
                item: id,
                source,
            })?;
        Ok(receipt)
    }

    /// Completes the items of `pr` using the specified method (approved or merged elsewhere).
    async fn complete_with(
        &mut self,
        about: &About<'_>,
        items: &[ItemId],
        look: &mut Look,
        method: CompleteMethod<'_>,
    ) -> Result<(), OwnerError> {
        let About { site, pr, url, now } = *about;
        for id in items {
            let round = self.round_of_item(site.team, *id)?;
            let mut team_mut = self
                .parts
                .state
                .team_mut(site.team)
                .ok_or_else(|| OwnerError::LostTeam {
                    team: site.team.clone(),
                })?;
            let mut item = team_mut.item_mut(*id).ok_or_else(|| OwnerError::LostItem {
                team: site.team.clone(),
                item: *id,
            })?;
            item.end_merge_conflict();
            let receipt = Self::complete_item_phase(&mut item, about, *id, method)?;
            if receipt.is_some() {
                team_mut
                    .record_round_merge(&round)
                    .map_err(|source| OwnerError::CloseRound {
                        round: round.clone(),
                        source,
                    })?;
            }
            self.close_item_round(site.team, *id, RoundEnd::Merged, now, look)?;
            let status = self
                .parts
                .state
                .team(site.team)
                .and_then(|team| team.item(*id))
                .ok_or_else(|| OwnerError::LostItem {
                    team: site.team.clone(),
                    item: *id,
                })?
                .status();
            look.events.push(EventKind::ItemStatus {
                team: site.team.clone(),
                item: *id,
                round: round.clone(),
                status,
            });
            look.changed = true;
            let span = tracing::error_span!("round", team = %site.team, rounds = %round);
            let _entered = span.enter();
            tracing::info!(
                event = LogEvent::ItemPhaseChanged.as_str(),
                team = %site.team,
                item = %id,
                phase = "done",
                pr = %pr.number,
                "an item is merged"
            );
        }
        // A restart uses the saved Done phases to deduplicate this notice. Never make
        // delivery visible while a failed save can still leave the items approved.
        self.parts.state.record_activities(Timestamp::now(&self.parts.clock)?);
        self.save().await?;
        let announcement = Announcement::Merged {
            team: site.team.clone(),
            pr: pr.number,
        };
        let items_text = items.iter().map(ToString::to_string).collect::<Vec<_>>().join(", ");
        let values = Variables::new()
            .with("team", site.team.as_str())
            .and_then(|v| v.with("pr", pr.number.to_string()))
            .and_then(|v| v.with("url", url))
            .and_then(|v| v.with("items", items_text));
        self.announce(
            site.pulls,
            site.lead,
            announcement,
            AutopilotNotice::Merged,
            values,
            now,
        );
        let receipt = match method {
            CompleteMethod::Approved(receipt) => receipt,
            CompleteMethod::MergedByHuman(receipt) => Some(receipt),
        };
        self.complete_carried_items(about, items.first().copied(), look, receipt)
            .await?;
        // A member that finished on another open round while the lead's pull request was open is told DONE again: its
        // work waited for this merge, and the lead is woken for it. It comes last: a notice that cannot be built must
        // not skip the human's announcement or the fetch of the base.
        self.resend_finished_members(site.team)?;
        let res = self
            .record_produced_list_questions(site.team, pr.number, items, receipt)
            .await;
        if let Err(e) = res {
            tracing::warn!(event = LogEvent::DaemonTaskFailed.as_str(), team = %site.team, pr = %pr.number, error = %error_chain(&e), "cannot record produced-list questions");
        }
        Ok(())
    }

    /// Finds open item rounds whose exact commits reached the refreshed base through a merge. A branch that merely sits
    /// on the base's first-parent line is not carried work, unless the description of the merged pull request names its
    /// item (`named`): then the description says the item is done and its branch has nothing outside the base.
    async fn carried_rounds_after_merge(
        &self,
        team_id: &TeamId,
        publisher: &Lead,
        named: &[ItemId],
    ) -> Result<Vec<(ItemId, RoundId)>, PublishError> {
        let git = self.worktree_git(&publisher.repo, &publisher.task, &publisher.agent)?;
        let base = self.base_branch(&publisher.repo)?;
        let base = Revision::Commit(self.base_tip(&publisher.repo, &git, &base).await?);
        let team = self
            .parts
            .state
            .team(team_id)
            .ok_or_else(|| OwnerError::LostTeam { team: team_id.clone() })?;
        let mut carried = Vec::new();
        for item in team.items() {
            let ItemPhase::InProgress { branch, .. } = item.phase() else {
                continue;
            };
            let Some(round) = team.round_of(item.id()).filter(|round| round.is_open()) else {
                continue;
            };
            let is_named = named.contains(&item.id());
            let result = async {
                let tip = git.rev_parse(&Revision::Branch(branch.clone())).await?;
                Ok::<bool, GitError>(
                    git.is_merged(&Revision::Commit(tip.clone()), &base, team).await?
                        && (is_named || !git.on_first_parent_line(&base, &tip).await?),
                )
            }
            .await;
            match result {
                Ok(true) => carried.push((item.id(), round.id().clone())),
                Ok(false) => {}
                Err(error) => {
                    // A missing or unreadable branch must not prevent other carried rounds from closing.
                    tracing::warn!(event = LogEvent::GitCallFailed.as_str(), team = %team_id,
                        item = %item.id(), %branch, error = %error_chain(&error),
                        "cannot check whether an item was carried by the merged pull request");
                }
            }
        }
        Ok(carried)
    }

    /// Delivers other working items with the exact pull request whose merge was just observed, and the items that its
    /// description names as done. `publishing` is the item the pull request was opened from, whose description is read.
    async fn complete_carried_items(
        &mut self,
        about: &About<'_>,
        publishing: Option<ItemId>,
        look: &mut Look,
        receipt: Option<&MergeReceipt>,
    ) -> Result<(), OwnerError> {
        let About { site, pr, now, .. } = *about;
        let Some(publisher) = self.pr_publisher(site.team, pr)? else {
            return Ok(());
        };
        self.fetch_base(&publisher).await;
        let named = self
            .items_named_by_description(site.team, &publisher, publishing)
            .await?;
        let rounds = match self.carried_rounds_after_merge(site.team, &publisher, &named).await {
            Ok(rounds) => rounds,
            Err(error) => {
                // The merge is already complete; an unavailable checkout leaves working items open, but a pending item
                // needs no git check.
                tracing::warn!(event = LogEvent::GitCallFailed.as_str(), team = %site.team,
                    error = %error_chain(&error), "cannot find items carried by the merged pull request");
                Vec::new()
            }
        };
        for (item, round) in rounds {
            let mut team = self
                .parts
                .state
                .team_mut(site.team)
                .ok_or_else(|| OwnerError::LostTeam {
                    team: site.team.clone(),
                })?;
            if let Err(refused) = team.deliver_round_with_pr(&round, pr.clone()) {
                // A refused claim leaves the round unchanged, as in ordinary delivery of work in the base.
                tracing::warn!(event = LogEvent::RoundChanged.as_str(), change = "delivered_in_base_refused",
                    team = %site.team, %round, %item, pr = pr.number.get().get(), error = %error_chain(&refused),
                    "member work already carried by the base was not delivered");
                continue;
            }
            self.finish_delivery(site.team, &round, now, look, receipt)?;
            self.save().await?;
            tracing::info!(event = LogEvent::RoundChanged.as_str(), change = "delivered_in_base",
                team = %site.team, %round, %item, pr = pr.number.get().get(),
                "member work already carried by the base was delivered");
        }
        self.complete_named_pending_items(about, &named, look, receipt).await
    }

    /// The items of `team_id` that the description of the merged pull request names as done. The description is the
    /// contribution of `publishing`, the item the pull request was opened from, read as the publication read it. An
    /// unreadable description names nothing: the merge is already complete.
    ///
    /// # Errors
    /// [`OwnerError::LostTeam`] if the team is gone.
    async fn items_named_by_description(
        &self,
        team_id: &TeamId,
        publisher: &Lead,
        publishing: Option<ItemId>,
    ) -> Result<Vec<ItemId>, OwnerError> {
        let valid: Vec<ItemId> = self
            .parts
            .state
            .team(team_id)
            .ok_or_else(|| OwnerError::LostTeam { team: team_id.clone() })?
            .items()
            .iter()
            .map(agent_core::state::ItemProgress::id)
            .collect();
        match self.lead_description_of(&publisher.task, publishing).await {
            Ok(text) => Ok(items_named_in_description(&text, &valid)),
            Err(error) => {
                tracing::warn!(event = LogEvent::RoundChanged.as_str(), change = "named_items_unreadable",
                    team = %team_id, error = %error_chain(&error),
                    "cannot read the items named by the merged pull request");
                Ok(Vec::new())
            }
        }
    }

    /// Closes the pending items among `named`, the items that the description of the merged pull request names as done.
    /// Nobody started them: each one gets a round that is opened and closed as merged with the pull request at once,
    /// the way a carried round is delivered, so that a done item keeps its round. A working item named there is closed
    /// by its carried round, and its open work stays open.
    ///
    /// # Errors
    /// [`OwnerError::LostTeam`] if the team is gone, [`OwnerError::Item`] if a pending item refuses the merge,
    /// [`OwnerError::OpenRound`] if its round cannot be opened.
    async fn complete_named_pending_items(
        &mut self,
        about: &About<'_>,
        named: &[ItemId],
        look: &mut Look,
        receipt: Option<&MergeReceipt>,
    ) -> Result<(), OwnerError> {
        let About { site, pr, now, .. } = *about;
        let team_id = site.team;
        for &id in named {
            let pending = self
                .parts
                .state
                .team(team_id)
                .and_then(|team| team.item(id))
                .is_some_and(|item| matches!(item.phase(), ItemPhase::Pending));
            if !pending {
                continue;
            }
            // The round opens while the item is pending and closes after it is done, as complete_with does.
            self.open_round(team_id, Some(id), now, look)?;
            {
                let mut team = self
                    .parts
                    .state
                    .team_mut(team_id)
                    .ok_or_else(|| OwnerError::LostTeam { team: team_id.clone() })?;
                let Some(mut item) = team.item_mut(id) else {
                    return Err(OwnerError::LostItem {
                        team: team_id.clone(),
                        item: id,
                    });
                };
                item.complete_unstarted_with_pr(pr, now)
                    .and_then(|()| match receipt {
                        Some(receipt) => item.record_merge(&receipt.head, receipt.commit.as_ref()),
                        None => Ok(()),
                    })
                    .map_err(|source| OwnerError::Item {
                        team: team_id.clone(),
                        item: id,
                        source,
                    })?;
            }
            self.close_item_round(team_id, id, RoundEnd::Merged, now, look)?;
            self.save().await?;
            tracing::info!(event = LogEvent::RoundChanged.as_str(), change = "named_item_completed",
                team = %team_id, %id, pr = pr.number.get().get(),
                "item named by the merged pull request was completed without work");
        }
        Ok(())
    }

    /// Queues `MemberFinished` notices again after the pull request of the lead's branch of `team` merged: one per
    /// member of an open round whose item is in progress and whose newest run ended DONE — the same notice as at the
    /// member's DONE, so that the lead is woken for the work that waited for the merge. The merged pull request's own
    /// rounds are already closed and their items done, so they are not among them.
    ///
    /// # Errors
    /// [`OwnerError::LostTeam`] if the team is gone, or the error of [`notice_for`].
    fn resend_finished_members(&mut self, team: &TeamId) -> Result<(), OwnerError> {
        let team_id = team;
        let team = self
            .parts
            .state
            .team(team)
            .ok_or_else(|| OwnerError::LostTeam { team: team.clone() })?;
        if team.publication() == PublicationMode::PerItem {
            return Ok(());
        }
        let mut resends = Vec::new();
        let mut members = std::collections::HashSet::new();
        for round in team.open_rounds() {
            let Some(progress) = round.item().and_then(|id| team.item(id)) else {
                continue;
            };
            let Some(assignee) = (match progress.phase() {
                ItemPhase::InProgress { assignee, .. } => Some(assignee),
                ItemPhase::Pending
                | ItemPhase::InReview { .. }
                | ItemPhase::Fixing { .. }
                | ItemPhase::Approved { .. }
                | ItemPhase::Done { .. } => None,
            }) else {
                continue;
            };
            let Some((role, member)) = finished_member(team, assignee, progress) else {
                continue;
            };
            if !members.insert(assignee) {
                continue;
            }
            if let Some(told) = notice_for(
                team,
                role,
                member,
                &RunEnd::Reported {
                    outcome: RunOutcome::Done,
                },
                None,
            )? {
                resends.push((told.to, told.notice));
            }
        }
        for (to, notice) in resends {
            self.outbox.push_back(Outbound {
                team: team_id.clone(),
                job: BusJob::Tell { to, notice },
            });
        }
        Ok(())
    }

    /// Refreshes the base cache after a merge. A failed refresh is logged; the next item retries the server lookup.
    pub(super) async fn fetch_base(&self, lead: &Lead) {
        let result = async {
            let git = self.worktree_git(&lead.repo, &lead.task, &lead.agent)?;
            let base = self.base_branch(&lead.repo)?;
            self.base_tip(&lead.repo, &git, &base).await?;
            Ok::<(), PublishError>(())
        }
        .await;
        if let Err(error) = result {
            tracing::warn!(
                event = LogEvent::GitCallFailed.as_str(),
                repo = %lead.repo,
                error = %error_chain(&error),
                "the base branch cannot be fetched after a merge: the next item must retry the remote"
            );
        }
    }
}

#[cfg(test)]
mod tests;
