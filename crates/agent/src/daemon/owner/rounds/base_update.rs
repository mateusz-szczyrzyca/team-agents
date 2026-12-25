//! Brings an approved per-item pull request up to the current base, and gates the result, before GitHub merges it.

use std::collections::BTreeSet;

use agent_core::config::StageName;
use agent_core::decide::before_merge::{BeforeMerge, MergeStep, before_merge};
use agent_core::decide::foreign_commits::{AfterReview, BranchCommit, after_review_released};
use agent_core::decide::release_merge::before_merge_current_release;
use agent_core::ids::{BranchName, ItemId, TeamId};
use agent_core::log::LogEvent;
use agent_core::state::{CommitId, GateOutcome, GateRecord, GateResult, GateTree, ItemMut, PullRequest, Timestamp};
use agent_core::status::TaskStatus;
use agent_runtime::git::{CheckedTip, Git, MergeOutcome, PickCleared, PickKind, Revision, TreeState};
use agent_runtime::history::log_decision;
use agent_runtime::process::error_chain;

use super::conflicts::ConflictStep;
use super::publish::{GATE_SEND_BACKS, ItemTip, Own, Site};
use super::{Lead, PublishError, Pulls};
use crate::daemon::owner::teams::Look;
use crate::daemon::owner::{Owner, OwnerError};

/// What the harness decided about the base of an approved per-item pull request before its merge.
pub(super) enum BaseStep {
    /// The harness merged the base and pushed it, or its gate runs: the next look decides.
    Wait,
    /// The head holds the current base and its gate passed, but it is not pushed yet: the checks of
    /// `[repo.stages] before_pr_merged` run on it first, and the push and the merge follow only when they pass; GitHub
    /// may then merge exactly `head`.
    BeforeMerge {
        /// The gated head, which GitHub is asked to merge once the checks passed on it.
        head: CommitId,
    },
    /// The base does not merge cleanly (`MergeBase`), or the gate did not pass and cannot be sent back (`AskHuman`):
    /// the item goes to the conflict flow for `head`.
    Conflict {
        /// What the daemon starts on the items of the pull request.
        step: ConflictStep,
        /// The head the decision was taken for.
        head: CommitId,
    },
    /// The gate of the merged head did not pass: the items go back to their holder as a base-gate fix, unless the lead
    /// has used up its send-backs.
    GateFailed {
        /// The base the head was merged with: it is the base of the fix pass.
        base: BranchName,
        /// The gate that did not pass on the head, kept as the cause of the fix pass.
        gate: GateResult,
    },
}

/// The two immutable commits whose roles are fixed before an approved base merge.
#[derive(Debug)]
struct BaseMergeCommits {
    /// The reviewed item's head before incorporating the base.
    tip: CommitId,
    /// The base commit obtained directly from the remote.
    base_commit: CommitId,
}

impl Owner {
    /// The head GitHub may merge for `pr` of `publisher` in this look, after its base was brought up to date: `None` while
    /// the harness waits (for the holder, for a push, for its gate) or hands the item on. A base that conflicts, or a gate
    /// that did not pass, starts the conflict flow or sends the items back to their holder; a failure is logged and tried
    /// again in a later look.
    ///
    /// # Errors
    /// [`OwnerError`] when the conflict flow cannot be started.
    #[expect(
        clippy::too_many_arguments,
        reason = "the committed test of the approval loss calls it with each value on its own; a struct of them is a refactoring of its own"
    )]
    pub(super) async fn base_ready_for_merge(
        &mut self,
        team: &TeamId,
        pulls: &Pulls,
        publisher: &Lead,
        pr: &PullRequest,
        items: &[ItemId],
        now: Timestamp,
        look: &mut Look,
    ) -> Result<Option<CommitId>, OwnerError> {
        if !self.approval_holds(team, publisher, pr, items).await? {
            return Ok(None);
        }
        let holder = self
            .parts
            .state
            .find_task(&publisher.task)
            .map(|found| found.member.status())
            .ok_or_else(|| OwnerError::LostTask {
                task: publisher.task.clone(),
            })?;
        let step = match self.update_base(team, publisher, (pr, items), holder).await {
            Ok(step) => step,
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::GitCallFailed.as_str(),
                    team = %team,
                    pr = %pr.number,
                    reason = %error_chain(&error),
                    "the base of an approved pull request cannot be merged: it is looked at again in a while"
                );
                return Ok(None);
            }
        };
        match step {
            BaseStep::BeforeMerge { head } => {
                // Only a repository with `before_pr_merged` checks needs the pull requests read here: without them the
                // look goes on at once, as before the checks existed.
                let checked = self
                    .config_for_team(team)
                    .repo(&publisher.repo)
                    .is_some_and(|configured| !configured.stages().checks(StageName::BeforePrMerged).is_empty());
                if checked {
                    let site = Site {
                        pulls,
                        team,
                        lead: publisher,
                    };
                    if !self
                        .stage_checks_ready(StageName::BeforePrMerged, &site, pr, items, &head, look)
                        .await?
                    {
                        return Ok(None);
                    }
                }
                if let Err(error) = self.push_gated_head(publisher, pr, &head).await {
                    tracing::warn!(
                        event = LogEvent::GitCallFailed.as_str(),
                        team = %team,
                        pr = %pr.number,
                        reason = %error_chain(&error),
                        "the base of an approved pull request cannot be merged: it is looked at again in a while"
                    );
                    return Ok(None);
                }
                self.watch.holder_waits.remove(&(team.clone(), pr.number));
                Ok(Some(head))
            }
            BaseStep::Wait => Ok(None),
            BaseStep::Conflict { step, head } => {
                self.start_merge_conflict(team, items, step, &head, now, look).await?;
                Ok(None)
            }
            BaseStep::GateFailed { base, gate } => {
                self.send_back_base_gate(team, publisher, items, (&base, gate), now, look)
                    .await?;
                Ok(None)
            }
        }
    }

    /// Whether the commits the approved branch got after the head its reviewers approved are only the harness's base
    /// merges. Any other commit, which the holder made after the approval, and any merge that carries a change of its
    /// own, sends `items` back to review: the reviewers look at the branch again and GitHub is not asked to merge it.
    /// Without a kept reviewed head the approval cannot be checked either, so `items` go back to review as well.
    ///
    /// # Errors
    /// [`OwnerError`] when the items cannot be sent back to review or the store cannot be saved.
    async fn approval_holds(
        &mut self,
        team: &TeamId,
        publisher: &Lead,
        pr: &PullRequest,
        items: &[ItemId],
    ) -> Result<bool, OwnerError> {
        let after = match self.read_after_approval(publisher, pr).await {
            Ok(Some(after)) => after,
            Ok(None) => {
                // Without the reviewed head nothing proves the branch is the one approved: a fresh review re-establishes
                // the approval and keeps a reviewed tip. The reopen happens once, so the look logs it once per pull request.
                log_decision(
                    "foreign_commit_check",
                    &format!("team={team}, pr={}", pr.number),
                    &"back to review: no reviewed head is kept for the branch",
                );
                self.each_item(team, items, |item: &mut ItemMut<'_>| {
                    item.reopen_review_after_conflict()
                })?;
                self.forget_conflict_base(team, pr.number);
                self.save().await?;
                return Ok(false);
            }
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::GitCallFailed.as_str(),
                    team = %team,
                    pr = %pr.number,
                    reason = %error_chain(&error),
                    "the commits after the approval of a pull request cannot be read: it is looked at again in a while"
                );
                return Ok(false);
            }
        };
        match after_review_released(
            &after.reviewed,
            &after.commits,
            |id| after.base_parents.contains(id),
            |merge| after.clean_merges.contains(&merge.commit),
            |commit| after.releases.contains(&commit.commit),
        ) {
            AfterReview::OnlyBaseMerges => Ok(true),
            AfterReview::Foreign { commit } => {
                log_decision(
                    "foreign_commit",
                    &format!("team={team}, pr={}, commit={commit}", pr.number),
                    &"back to review: the holder committed after the approval",
                );
                self.each_item(team, items, |item: &mut ItemMut<'_>| {
                    item.reopen_review_after_conflict()
                })?;
                self.forget_conflict_base(team, pr.number);
                self.save().await?;
                Ok(false)
            }
        }
    }

    /// Reads what the approved branch of `pr` got after the reviewed head, the second parents among those commits that
    /// are in the base, and which merges among them are clean. `None` when the harness kept no reviewed head for the
    /// branch.
    ///
    /// # Errors
    /// [`PublishError`] when git cannot be read or the base cannot be fetched.
    async fn read_after_approval(
        &self,
        publisher: &Lead,
        pr: &PullRequest,
    ) -> Result<Option<AfterApproval>, PublishError> {
        let git = self.worktree_git(&publisher.repo, &publisher.task, &publisher.agent)?;
        let Some(reviewed) = git.reviewed_tip(&pr.branch).await? else {
            return Ok(None);
        };
        self.read_after(publisher, pr, reviewed).await.map(Some)
    }

    /// Whether commits after `reviewed` are clean base merges or recognised harness releases. A fixing item
    /// whose findings were dismissed is judged by the head its reviewers saw, which the state keeps.
    ///
    /// # Errors
    /// [`PublishError`] when git cannot be read or the base cannot be fetched.
    pub(super) async fn only_base_merges_since(
        &self,
        publisher: &Lead,
        pr: &PullRequest,
        reviewed: CommitId,
    ) -> Result<bool, PublishError> {
        let after = self.read_after(publisher, pr, reviewed).await?;
        Ok(matches!(
            after_review_released(
                &after.reviewed,
                &after.commits,
                |id| after.base_parents.contains(id),
                |merge| after.clean_merges.contains(&merge.commit),
                |commit| after.releases.contains(&commit.commit),
            ),
            AfterReview::OnlyBaseMerges
        ))
    }

    /// Reads the commits the branch of `pr` got after `reviewed`, as [`Owner::read_after_approval`] does.
    ///
    /// # Errors
    /// [`PublishError`] when git cannot be read.
    async fn read_after(
        &self,
        publisher: &Lead,
        pr: &PullRequest,
        reviewed: CommitId,
    ) -> Result<AfterApproval, PublishError> {
        let git = self.worktree_git(&publisher.repo, &publisher.task, &publisher.agent)?;
        let base = self.base_branch(&publisher.repo)?;
        let ItemTip { tip, checked_out } = self.item_tip(publisher, &pr.branch).await?;
        if !checked_out {
            // The branch is not out in the worktree: `update_base` sends it to the human, and nothing is read here.
            return Ok(AfterApproval {
                reviewed,
                commits: Vec::new(),
                base_parents: BTreeSet::new(),
                clean_merges: BTreeSet::new(),
                releases: BTreeSet::new(),
            });
        }
        let base_tip = self.base_tip(&publisher.repo, &git, &base).await?;
        let commits = git.commits_after(&reviewed, &tip).await?;
        let releases = self
            .release_commits(publisher, pr.number, &git, &reviewed, &tip)
            .await?
            .into_iter()
            .map(|(commit, _)| commit)
            .collect();
        let mut base_parents = BTreeSet::new();
        let mut clean_merges = BTreeSet::new();
        for commit in &commits {
            if let Some(second) = commit.parents.get(1)
                && git
                    .is_ancestor(&Revision::Commit(second.clone()), &Revision::Commit(base_tip.clone()))
                    .await?
            {
                base_parents.insert(second.clone());
                if git.merge_is_clean(commit).await? || self.release_merge_is_clean(publisher, &git, commit).await? {
                    clean_merges.insert(commit.commit.clone());
                }
            }
        }
        Ok(AfterApproval {
            reviewed,
            commits,
            base_parents,
            clean_merges,
            releases,
        })
    }

    /// Sends the items of an approved pull request back to their holder as a base-gate fix, which keeps the failed gate
    /// as its cause. Once the lead has used up its [`GATE_SEND_BACKS`], the human is asked instead.
    ///
    /// # Errors
    /// [`OwnerError`] when an item is no longer approved, or the conflict flow cannot be started.
    async fn send_back_base_gate(
        &mut self,
        team: &TeamId,
        publisher: &Lead,
        items: &[ItemId],
        (base, gate): (&BranchName, GateResult),
        now: Timestamp,
        look: &mut Look,
    ) -> Result<(), OwnerError> {
        tracing::warn!(
            event = LogEvent::MergeBaseGateFailed.as_str(),
            team = %team,
            task = %publisher.task,
            head = %gate.head,
            "the gate did not pass on an approved pull request after its base merge"
        );
        if self.parts.state.escalations().sent_back(&publisher.task) >= GATE_SEND_BACKS {
            let head = gate.head.clone();
            return self
                .start_merge_conflict(team, items, ConflictStep::AskHuman, &head, now, look)
                .await;
        }
        for id in items {
            let mut team_mut = self
                .parts
                .state
                .team_mut(team)
                .ok_or_else(|| OwnerError::LostTeam { team: team.clone() })?;
            let mut item = team_mut.item_mut(*id).ok_or_else(|| OwnerError::LostItem {
                team: team.clone(),
                item: *id,
            })?;
            item.start_base_gate_fix(publisher.agent.clone(), base.clone(), gate.clone(), now)?;
        }
        self.parts
            .state
            .escalations_mut()
            .count_send_back(publisher.task.clone());
        self.save().await?;
        Ok(())
    }

    /// Decides the next step for the approved pull request `pr` from what git and the gate say, and does it: waits for the
    /// holder, merges the base into the branch, starts the gate, or lets the merge go ahead at the head that passed.
    ///
    /// The approval survives clean base merges, owned resolutions and recognised releases; other conflicts or a failed gate go to the holder or
    /// the human.
    ///
    /// # Errors
    /// [`PublishError`] when git or the store cannot be read, or the base cannot be fetched.
    async fn update_base(
        &mut self,
        team: &TeamId,
        publisher: &Lead,
        (pr, items): (&PullRequest, &[ItemId]),
        holder: TaskStatus,
    ) -> Result<BaseStep, PublishError> {
        let git = self.worktree_git(&publisher.repo, &publisher.task, &publisher.agent)?;
        let base = self.base_branch(&publisher.repo)?;
        let base_commit = self.base_tip(&publisher.repo, &git, &base).await?;
        let ItemTip { tip, checked_out } = self.item_tip(publisher, &pr.branch).await?;
        if !checked_out {
            // The merge and the gate run in the worktree: a branch that is not out there is the human's to see.
            return Ok(BaseStep::Conflict {
                step: ConflictStep::AskHuman,
                head: tip,
            });
        }
        let holds_base = git
            .is_ancestor(&Revision::Commit(base_commit.clone()), &Revision::Commit(tip.clone()))
            .await?;
        let own = self.own_gate_state(&publisher.task, &tip);
        if holds_base && own == Own::Running {
            return Ok(BaseStep::Wait);
        }
        let record = self.parts.store.load_gate_record(&publisher.task).await?;
        let gate = gate_at(record.as_ref(), &tip);
        if holds_base && gate.is_none() && matches!(own, Own::Ran { .. }) {
            // The gate of the harness ran on this head and left no pass the merge can rely on (a pass on a tree that was
            // not clean, or no record): running it again would not change that, so the human decides.
            return Ok(BaseStep::Conflict {
                step: ConflictStep::AskHuman,
                head: tip,
            });
        }
        let facts = BeforeMerge {
            holds_base,
            head: tip.clone(),
            gate,
            holder,
            tree_clean: tracked_files_clean(&git).await?,
            // A conflict is found by the merge itself, which is aborted at once: nothing is left of it between looks.
            base_merge_conflicted: false,
        };
        let release_facts = self.release_facts(publisher, pr, &git, &base_commit, &tip).await?;
        let release_on_base = match release_facts.as_ref().and_then(|facts| facts.pending_release.as_ref()) {
            Some(release) => {
                git.is_ancestor(
                    &Revision::Commit(base_commit.clone()),
                    &Revision::Commit(release.clone()),
                )
                .await?
            }
            None => true,
        };
        let step = match &release_facts {
            Some(release) => before_merge_current_release(&facts, release, release_on_base),
            None => before_merge(&facts),
        };
        match step {
            MergeStep::WaitHolder => {
                if self.watch.holder_waits.insert((team.clone(), pr.number)) {
                    log_decision(
                        "wait_holder",
                        &format!("team={team}, pr={}, holder={holder:?}", pr.number),
                        &"the holder is working or has changes in its tree: the base is merged when it is done",
                    );
                }
                Ok(BaseStep::Wait)
            }
            MergeStep::Conflict => Ok(BaseStep::Conflict {
                step: ConflictStep::MergeBase,
                head: tip,
            }),
            MergeStep::UpdateBase => {
                let commits = BaseMergeCommits { tip, base_commit };
                self.merge_base(team, publisher, (pr, items), &git, commits).await
            }
            MergeStep::StartGate => {
                if self.release_repo(publisher).is_some() {
                    git.push_commit(&pr.branch, &tip).await?;
                }
                self.start_own_gate(&publisher.task, &tip, false);
                Ok(BaseStep::Wait)
            }
            MergeStep::GateFailed => {
                let pending = release_facts.as_ref().and_then(|facts| facts.pending_release.as_ref());
                self.gate_failed_step(team, publisher, pr, &git, (base, tip), (record, pending))
                    .await
            }
            MergeStep::Release => self.make_release(team, publisher, pr, &git, (&base_commit, tip)).await,
            MergeStep::RevertRelease => {
                let commit = release_facts
                    .as_ref()
                    .and_then(|facts| facts.pending_release.as_ref())
                    .ok_or(PublishError::Lost)?;
                let on_conflict = if holds_base {
                    ConflictStep::AskHuman
                } else {
                    ConflictStep::MergeBase
                };
                self.revert_release(team, publisher, pr, &git, (commit, tip), on_conflict)
                    .await
            }
            // The push waits for the checks before merging: see `base_ready_for_merge`.
            MergeStep::Merge => Ok(BaseStep::BeforeMerge { head: tip }),
        }
    }

    /// Pushes the gated `head` of `pr` to its branch, where GitHub finds what it is asked to merge. A push that origin
    /// refuses is an error, and nothing is merged.
    ///
    /// # Errors
    /// [`PublishError`] when the worktree of `publisher` cannot be used or the push fails.
    async fn push_gated_head(&self, publisher: &Lead, pr: &PullRequest, head: &CommitId) -> Result<(), PublishError> {
        let git = self.worktree_git(&publisher.repo, &publisher.task, &publisher.agent)?;
        git.push_commit(&pr.branch, head).await?;
        Ok(())
    }

    /// Reverts any pending release commit before handing a failed merge gate back to the holder, so the holder never
    /// builds on a harness release commit.
    async fn gate_failed_step(
        &self,
        team: &TeamId,
        publisher: &Lead,
        pr: &PullRequest,
        git: &Git,
        (base, tip): (BranchName, CommitId),
        (record, pending_release): (Option<GateRecord>, Option<&CommitId>),
    ) -> Result<BaseStep, PublishError> {
        let Some(record) = record else {
            return Ok(BaseStep::Conflict {
                step: ConflictStep::AskHuman,
                head: tip,
            });
        };
        if let Some(commit) = pending_release {
            match self
                .revert_release(team, publisher, pr, git, (commit, tip), ConflictStep::AskHuman)
                .await?
            {
                BaseStep::Wait => {}
                conflict @ BaseStep::Conflict { .. } => return Ok(conflict),
                BaseStep::BeforeMerge { .. } | BaseStep::GateFailed { .. } => {
                    return Err(PublishError::Lost);
                }
            }
        }
        Ok(BaseStep::GateFailed {
            base,
            gate: record.result,
        })
    }

    /// Merges the current base into the head `tip` of `pr`, pushes the merge and starts its gate; a base that does not
    /// merge cleanly is aborted and left to the holder, and a branch that carries commits of another item is left to the
    /// human.
    ///
    /// # Errors
    /// [`PublishError`] when git cannot merge, abort or push.
    async fn merge_base(
        &mut self,
        team: &TeamId,
        publisher: &Lead,
        (pr, items): (&PullRequest, &[ItemId]),
        git: &Git,
        BaseMergeCommits { tip, base_commit }: BaseMergeCommits,
    ) -> Result<BaseStep, PublishError> {
        let base = self.base_branch(&publisher.repo)?;
        // The base merge adds only commits that are on the base, so the commits that could be foreign are the item's own:
        // they are checked before the merge, which leaves nothing to undo when one is found.
        let others = self.other_item_branches(team, &publisher.repo, items, &pr.branch);
        let checked = CheckedTip {
            tip: tip.clone(),
            published: None,
        };
        let foreign = git
            .foreign_commits_of(&Revision::Commit(base_commit.clone()), &checked, &others)
            .await?;
        if !foreign.is_empty() {
            tracing::warn!(
                event = LogEvent::PublishForeignCommits.as_str(),
                team = %team,
                pr = %pr.number,
                from_items = foreign.from_items.len(),
                merges = foreign.merges.len(),
                "the approved branch carries foreign commits or a non-base merge: the base is not merged into it"
            );
            return Ok(BaseStep::Conflict {
                step: ConflictStep::AskHuman,
                head: tip,
            });
        }
        // A revert or cherry-pick the holder finished but did not conclude leaves its state on a clean tree, and git
        // refuses to merge then; it is cleared as before a switch to the next item (#1151, #749), with files git does not
        // track left aside as `tracked_files_clean` does. Never aborted.
        let cleared = match git.quit_finished_pick_beside_untracked().await? {
            PickCleared::Nothing => "",
            PickCleared::Quit(kind) => pick_name(kind),
            PickCleared::Kept(_) => return Ok(BaseStep::Wait),
        };
        let message = format!("Merge {base} into {} before merging #{}", pr.branch, pr.number);
        let head = match git
            .merge_revision_no_ff(&Revision::Commit(base_commit), &message)
            .await?
        {
            MergeOutcome::Conflicted => {
                let resolved = self.resolve_release_conflicts(publisher, git).await;
                match resolved {
                    Ok(Some(paths)) => {
                        let head = match git.conclude_merge(&paths).await {
                            Ok(head) => head,
                            Err(error) => {
                                return Err(abort_failed_release_merge(git, error.into()).await);
                            }
                        };
                        let files = paths.iter().map(ToString::to_string).collect::<Vec<_>>().join(", ");
                        tracing::info!(event = LogEvent::ReleaseConflictResolved.as_str(), team = %team,
                            pr = %pr.number, files = %files, "release-owned conflict hunks took the base version");
                        head
                    }
                    Ok(None) => {
                        git.merge_abort().await?;
                        return Ok(BaseStep::Conflict {
                            step: ConflictStep::MergeBase,
                            head: tip,
                        });
                    }
                    Err(error) => return Err(abort_failed_release_merge(git, error).await),
                }
            }
            MergeOutcome::AlreadyUpToDate => return Ok(BaseStep::Wait),
            MergeOutcome::Merged { head } => head,
        };
        git.push_commit(&pr.branch, &head).await?;
        if self.release_repo(publisher).is_none() {
            tracing::info!(event = LogEvent::MergeBaseUpdated.as_str(), team = %team, pr = %pr.number,
                base = %base, old_head = %tip, head = %head, cleared,
                "the current base was merged into the approved pull request and pushed: its gate runs now");
            self.start_own_gate(&publisher.task, &head, false);
        } else {
            // With a release table the release commit comes first: the gate starts on it in a later look.
            tracing::info!(event = LogEvent::MergeBaseUpdated.as_str(), team = %team, pr = %pr.number,
                base = %base, old_head = %tip, head = %head, cleared,
                "the current base was merged into the approved pull request and pushed");
        }
        Ok(BaseStep::Wait)
    }
}

/// Aborts cleanup after a failed resolution, retaining the original failure if cleanup also fails.
async fn abort_failed_release_merge(git: &Git, error: PublishError) -> PublishError {
    if let Err(cleanup) = git.merge_abort().await {
        // The resolution failure is already being returned; report the cleanup failure without replacing its cause.
        tracing::warn!(event = LogEvent::GitCallFailed.as_str(), reason = %error_chain(&cleanup),
            "cannot abort a failed release conflict resolution");
    }
    error
}

/// The result of the gate that ran on `tip`, as the decision of the next merge step may rely on it: a pass on a tree that
/// was not clean says nothing about the commit, and a result of another commit does not count.
fn gate_at(record: Option<&GateRecord>, tip: &CommitId) -> Option<GateResult> {
    let record = record.filter(|record| &record.result.head == tip)?;
    if record.result.outcome == GateOutcome::Passed && record.tree == GateTree::NotClean {
        return None;
    }
    Some(record.result.clone())
}

/// Whether the worktree of `git` has no change to a tracked file: files that git does not track, which the agents' tools
/// leave behind, do not stop a merge of the base and are not the holder's work in progress.
///
/// # Errors
/// [`agent_runtime::git::GitError`] when git cannot say.
async fn tracked_files_clean(git: &Git) -> Result<bool, agent_runtime::git::GitError> {
    Ok(match git.tree_state().await? {
        TreeState::Clean => true,
        TreeState::Dirty(entries) => entries
            .iter()
            .all(|entry| matches!(entry.index, '?' | '!') && matches!(entry.worktree, '?' | '!')),
    })
}

/// What the approved branch of a pull request got after the head its reviewers approved, as git shows it.
struct AfterApproval {
    /// The head the reviewers approved: the reviewed tip of the branch.
    reviewed: CommitId,
    /// The commits on the first-parent line after `reviewed`, oldest first, with their parents.
    commits: Vec<BranchCommit>,
    /// The second parents of `commits` that are ancestors of the base: the merges of the base.
    base_parents: BTreeSet<CommitId>,
    /// The merges among `commits` that hold what git makes of their parents and nothing else: the clean ones.
    clean_merges: BTreeSet<CommitId>,
    /// Recognised single-parent release and revert commits made with the holder identity.
    releases: BTreeSet<CommitId>,
}

/// The name of a finished pick in the log: `revert` or `cherry-pick`.
fn pick_name(kind: PickKind) -> &'static str {
    match kind {
        PickKind::Revert => "revert",
        PickKind::CherryPick => "cherry-pick",
    }
}
