//! Brings an approved per-item pull request up to the current base, and gates the result, before GitHub merges it.

use agent_core::ids::{BranchName, ItemId, TeamId};
use agent_core::log::LogEvent;
use agent_core::state::{CommitId, GateResult, PullRequest, Timestamp};
use agent_runtime::git::{MergeOutcome, Revision};
use agent_runtime::process::error_chain;

use super::conflicts::ConflictStep;
use super::publish::{GATE_SEND_BACKS, ItemTip, Own};
use super::{Lead, PublishError};
use crate::daemon::owner::teams::Look;
use crate::daemon::owner::{Owner, OwnerError};

/// What the harness decided about the base of an approved per-item pull request before its merge.
pub(super) enum BaseStep {
    /// The head holds the current base and needs no gate: GitHub may merge it now.
    Ready,
    /// The harness merged the base and pushed it, or its gate runs: the next look decides.
    Wait,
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

/// Whether the head needs the gate before its merge, decided from two facts: `base_contained` says whether the base tip
/// is an ancestor of the head, `reviewed_here` whether the head is the tip the reviewers approved. A head the reviewers
/// approved on the current base was gated before its approval; any other head was merged here and is gated now.
pub(super) const fn needs_gate(base_contained: bool, reviewed_here: bool) -> bool {
    !(base_contained && reviewed_here)
}

impl Owner {
    /// Whether `pr` of `publisher` may be merged in this look, after its base was brought up to date. A base that
    /// conflicts, or a gate that did not pass, starts the conflict flow for `items`; a step still running is waited for,
    /// and a failure is logged and tried again in a later look.
    ///
    /// # Errors
    /// [`OwnerError`] when the conflict flow cannot be started.
    pub(super) async fn base_ready_for_merge(
        &mut self,
        team: &TeamId,
        publisher: &Lead,
        pr: &PullRequest,
        items: &[ItemId],
        now: Timestamp,
        look: &mut Look,
    ) -> Result<bool, OwnerError> {
        let step = match self.update_base(team, publisher, pr).await {
            Ok(step) => step,
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::GitCallFailed.as_str(),
                    team = %team,
                    pr = %pr.number,
                    reason = %error_chain(&error),
                    "the base of an approved pull request cannot be merged: it is looked at again in a while"
                );
                return Ok(false);
            }
        };
        match step {
            BaseStep::Ready => Ok(true),
            BaseStep::Wait => Ok(false),
            BaseStep::Conflict { step, head } => {
                self.start_merge_conflict(team, items, step, &head, now, look).await?;
                Ok(false)
            }
            BaseStep::GateFailed { base, gate } => {
                self.send_back_base_gate(team, publisher, items, (&base, gate), now, look)
                    .await?;
                Ok(false)
            }
        }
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

    /// Merges the current base into the approved head of `pr` when the base moved, pushes it, and reports whether the
    /// merge may go ahead: the gate of the harness must have passed on the head that GitHub would merge.
    ///
    /// The approval stays valid across this clean merge; a conflict or a failed gate goes to the human or the lead.
    ///
    /// # Errors
    /// [`PublishError`] when git or the store cannot be read, or the base cannot be fetched.
    pub(super) async fn update_base(
        &mut self,
        team: &TeamId,
        publisher: &Lead,
        pr: &PullRequest,
    ) -> Result<BaseStep, PublishError> {
        let git = self.worktree_git(&publisher.repo, &publisher.task, &publisher.agent)?;
        let base = self.base_branch(&publisher.repo)?;
        git.fetch(&base).await?;
        let ItemTip { tip, checked_out } = self.item_tip(publisher, &pr.branch).await?;
        if !checked_out {
            // The merge and the gate run in the worktree: a branch that is not out there is the human's to see.
            return Ok(BaseStep::Conflict {
                step: ConflictStep::AskHuman,
                head: tip,
            });
        }
        let base_commit = git.rev_parse(&Revision::RemoteBranch(base.clone())).await?;
        let base_contained = git
            .is_ancestor(&Revision::Commit(base_commit.clone()), &Revision::Commit(tip.clone()))
            .await?;
        let reviewed_here = git.reviewed_tip(&pr.branch).await?.as_ref() == Some(&tip);
        if !base_contained {
            let message = format!("Merge {base} into {} before the merge", pr.branch);
            match git.merge_remote_no_ff(&base, &message).await? {
                MergeOutcome::Conflicted => {
                    git.merge_abort().await?;
                    return Ok(BaseStep::Conflict {
                        step: ConflictStep::MergeBase,
                        head: tip,
                    });
                }
                MergeOutcome::AlreadyUpToDate => {}
                MergeOutcome::Merged { head } => {
                    // FOREIGN-CHECK-PENDING: the foreign-commit check of part 3 is for the coordinator to integrate after part 3 lands.
                    git.push_commit(&pr.branch, &head).await?;
                    tracing::info!(
                        event = LogEvent::MergeBaseUpdated.as_str(),
                        team = %team,
                        pr = %pr.number,
                        base = %base,
                        head = %head,
                        "the current base was merged into the approved pull request and pushed: its gate runs now"
                    );
                    self.start_own_gate(&publisher.task, &head, false);
                    return Ok(BaseStep::Wait);
                }
            }
        }
        if !needs_gate(base_contained, reviewed_here) {
            return Ok(BaseStep::Ready);
        }
        self.gate_base_head(publisher, team, pr, tip, base).await
    }

    /// Reads the gate of the harness for `tip`, the head GitHub would merge: a pass lets the merge go ahead, a run that
    /// did not pass goes to the human, and a gate not yet started is started and waited for.
    async fn gate_base_head(
        &mut self,
        publisher: &Lead,
        team: &TeamId,
        pr: &PullRequest,
        tip: CommitId,
        base: BranchName,
    ) -> Result<BaseStep, PublishError> {
        let own = self.own_gate_state(&publisher.task, &tip);
        if own == Own::Running {
            return Ok(BaseStep::Wait);
        }
        let record = self.parts.store.load_gate_record(&publisher.task).await?;
        if record
            .as_ref()
            .is_some_and(|record| record.result.head == tip && record.counts_as_pass())
        {
            return Ok(BaseStep::Ready);
        }
        match own {
            Own::NotRun => {
                self.start_own_gate(&publisher.task, &tip, false);
                Ok(BaseStep::Wait)
            }
            Own::Ran { .. } => {
                tracing::warn!(
                    event = LogEvent::MergeBaseGateFailed.as_str(),
                    team = %team,
                    pr = %pr.number,
                    task = %publisher.task,
                    head = %tip,
                    "the gate did not pass on the approved pull request after its base merge: its items are sent back"
                );
                match record {
                    Some(record) if record.result.head == tip => Ok(BaseStep::GateFailed {
                        base,
                        gate: record.result,
                    }),
                    _ => Ok(BaseStep::Conflict {
                        step: ConflictStep::AskHuman,
                        head: tip,
                    }),
                }
            }
            Own::Running => Ok(BaseStep::Wait),
        }
    }
}
