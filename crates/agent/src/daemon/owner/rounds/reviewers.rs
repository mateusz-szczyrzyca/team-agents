//! The reviewers: choosing the required free investigators for a pull request, giving them worktrees at its head, and asking them
//! for their reviews.

use std::str::FromStr;

use agent_core::config::AbsolutePath;
use agent_core::history::HistoryEvent;
use agent_core::ids::{AgentName, BranchName, ItemId, TaskId, TeamId};
use agent_core::log::LogEvent;
use agent_core::state::{CommitId, ItemPhase, Member, Participant, PullRequest, Review, ReviewOutcome, Timestamp};
use agent_runtime::git::{Git, Revision, WorktreeBranch};
use agent_runtime::history::log_decision;
use agent_runtime::process::error_chain;

use super::super::teams::Look;
use crate::daemon::merge::{count, review_deliveries};
use crate::daemon::review::{Reviewer, Slot, free_reviewers, select_reviewers};
use crate::daemon::team::{Why, task_branch};
use agent_core::decide::investigator::refused_investigators;

use super::super::{Owner, OwnerError};
use super::{Lead, PublishError};

/// A review of the task `task` that waits for its outcome, asked at `now`.
pub(super) fn pending_review(reviewer: &agent_core::ids::InvestigatorName, task: &TaskId, now: Timestamp) -> Review {
    Review {
        reviewer: reviewer.clone(),
        task: task.clone(),
        requested_at: now,
        outcome: ReviewOutcome::Pending,
    }
}

/// Keeps `head` as the reviewed tip of `branch` once its reviewers are asked. An approval holds only for commits after
/// the head the reviewers saw: without this, a review asked again keeps the tip of the first publication and every
/// approval of the new head is sent back (#709). A tip that cannot be kept sends the approval back to review once more,
/// so the reviews asked stand and the failure is only logged.
async fn keep_reviewed_tip(git: &Git, branch: &BranchName, head: &CommitId) {
    if let Err(error) = git.record_reviewed(branch, head).await {
        tracing::warn!(
            event = LogEvent::GitCallFailed.as_str(),
            branch = %branch,
            reason = %error_chain(&error),
            "what the reviewers were asked to look at cannot be kept"
        );
    }
}

impl Owner {
    /// Asks the required free investigators from outside the team for the reviews of each pull request that has none asked.
    pub(super) async fn ask_for_reviews(&mut self, team_id: &TeamId, look: &mut Look) -> Result<(), OwnerError> {
        let waiting = self.pull_requests_without_reviews(team_id);
        if waiting.is_empty() {
            return Ok(());
        }
        let lead = self.lead_of(team_id)?;
        for (pr, items) in waiting {
            let now = Timestamp::now(&self.parts.clock)?;
            match self.try_ask(team_id, &lead, &pr, &items, now).await {
                Ok(true) => look.changed = true,
                // Fewer than the required investigators are free: the pull request waits for them.
                Ok(false) => {}
                Err(error) => {
                    tracing::warn!(
                        event = LogEvent::GitCallFailed.as_str(),
                        team = %team_id,
                        pr = %pr.number,
                        error = %error_chain(&error),
                        "the reviews of a pull request cannot be asked for: it is tried again at the next look"
                    );
                }
            }
        }
        Ok(())
    }

    /// The pull requests of `team` that are open and have no review asked, with their items.
    pub(super) fn pull_requests_without_reviews(&self, team: &TeamId) -> Vec<(PullRequest, Vec<ItemId>)> {
        let mut found: Vec<(PullRequest, Vec<ItemId>)> = Vec::new();
        let Some(team) = self.parts.state.team(team) else {
            return found;
        };
        for progress in team.items() {
            let ItemPhase::InReview { pr, reviews } = progress.phase() else {
                continue;
            };
            if !reviews.is_empty() {
                continue;
            }
            match found.iter_mut().find(|(known, _)| known.number == pr.number) {
                Some((_, items)) => items.push(progress.id()),
                None => found.push((pr.clone(), vec![progress.id()])),
            }
        }
        found
    }

    /// Asks the required reviewers for `pr`; `false` when too few are free.
    ///
    /// The worktrees of the reviewers are made, or moved to the commit under review, before the state records the
    /// reviews, so that a reviewer that is queued has a worktree to work in; the ones that were made are removed again
    /// when something later fails, and the state changes as a whole or not at all.
    pub(super) async fn try_ask(
        &mut self,
        team_id: &TeamId,
        lead: &Lead,
        pr: &PullRequest,
        items: &[ItemId],
        now: Timestamp,
    ) -> Result<bool, PublishError> {
        let free = free_reviewers(&self.parts.state, &self.parts.settings.config, team_id);
        let among: Vec<_> = free.iter().map(|r| r.name.clone()).collect();
        let required = items
            .first()
            .and_then(|id| self.parts.state.team(team_id)?.item(*id)?.findings()?.review_count());
        let required = required.unwrap_or(agent_core::config::ReviewCount::TWO);
        let Some(required) = std::num::NonZeroUsize::new(required.get()) else {
            return Err(PublishError::Lost);
        };
        let chosen = select_reviewers(
            &self.parts.state,
            &self.parts.settings.config,
            team_id,
            required,
            // An investigator its provider refused reviews nothing until its return.
            &refused_investigators(&self.parts.state, &self.parts.settings.config, now),
            &mut self.parts.rng,
        );
        let rounds: Vec<_> = self
            .parts
            .state
            .team(team_id)
            .into_iter()
            .flat_map(agent_core::state::Team::rounds)
            .filter(|round| round.item().is_some_and(|item| items.contains(&item)))
            .map(|round| round.id().clone())
            .collect();
        let Some(chosen) = chosen else {
            for round in rounds {
                self.watch
                    .waits
                    .insert(round, agent_core::decide::wait::Obligation::FreeInvestigator);
            }
            return Ok(false);
        };
        for round in rounds {
            self.watch.waits.remove(&round);
        }
        let chosen_names: Vec<_> = chosen.iter().map(|r| r.name.as_str()).collect();
        log_decision(
            "choose_reviewers",
            &format!("pr={}, among={among:?}", pr.number),
            &format!("{chosen_names:?}"),
        );
        let git = self.worktree_git(&lead.repo, &lead.task, &lead.agent)?;
        let Some(head) = git.branch_tip(&pr.branch).await? else {
            return Ok(false);
        };
        let ledgers = self.changed_explanations(team_id, items, &git, &head).await?;
        let mut prepared = Prepared::default();
        for reviewer in chosen {
            if let Err(error) = self
                .prepare_reviewer(&git, lead, reviewer, &head, now, &mut prepared)
                .await
            {
                self.undo(&git, &prepared.made).await;
                return Err(error);
            }
        }
        if let Err(error) = self.record_reviews(team_id, items, &prepared) {
            self.undo(&git, &prepared.made).await;
            return Err(error);
        }
        keep_reviewed_tip(&git, &pr.branch, &head).await;
        for (id, ledger) in ledgers {
            let mut team = self.parts.state.team_mut(team_id).ok_or(PublishError::Lost)?;
            let mut item = team.item_mut(id).ok_or(PublishError::Lost)?;
            *item.findings_mut().ok_or(PublishError::Lost)? = ledger;
        }
        let pass = count(self.review_passes_of(team_id, items));
        let rounds = self.rounds_of_items(team_id, items);
        for review in &prepared.reviews {
            self.record_event(
                team_id,
                rounds.clone(),
                HistoryEvent::ReviewAsked {
                    pr: pr.number,
                    pass,
                    head: head.clone(),
                    reviewer: review.reviewer.clone(),
                    task: review.task.clone(),
                    among: among.clone(),
                },
            );
        }
        tracing::info!(
            event = LogEvent::ReviewsRequested.as_str(),
            team = %team_id,
            pr = %pr.number,
            reviewers = prepared.reviews.len(),
            "reviews are asked for"
        );
        Ok(true)
    }

    /// Reads which accepted findings changed, before recording a new verification pass.
    async fn changed_explanations(
        &self,
        team_id: &TeamId,
        items: &[ItemId],
        git: &Git,
        head: &CommitId,
    ) -> Result<Vec<(ItemId, agent_core::state::Findings)>, PublishError> {
        let mut ledgers = Vec::new();
        for id in items {
            let Some(mut ledger) = self
                .parts
                .state
                .team(team_id)
                .and_then(|t| t.item(*id))
                .and_then(|i| i.findings())
                .cloned()
            else {
                continue;
            };
            let bases: std::collections::HashSet<_> = ledger
                .disputes()
                .into_iter()
                .flat_map(|d| d.accepted_heads.values().cloned())
                .collect();
            for base in bases {
                let changes = git.range_changes(&base, head).await?;
                ledger.changed_since_acceptance(&base, &changes);
            }
            ledgers.push((*id, ledger));
        }
        Ok(ledgers)
    }

    /// Gets the worktree of `reviewer` ready for `head`: its own is moved there, or a new task with a worktree is made.
    pub(super) async fn prepare_reviewer(
        &mut self,
        git: &Git,
        lead: &Lead,
        reviewer: Reviewer,
        head: &CommitId,
        now: Timestamp,
        prepared: &mut Prepared,
    ) -> Result<(), PublishError> {
        let agent: AgentName = reviewer.name.as_str().parse()?;
        let task = match reviewer.slot {
            Slot::Task(task) => {
                self.worktree_git(&lead.repo, &task, &agent)?.detach(head).await?;
                task
            }
            Slot::New => {
                let task = TaskId::generate(&self.parts.clock, &mut self.parts.rng)?;
                let (path, branch) = self.make_worktree(git, lead, &agent, &task, head).await?;
                let member = Member::new(task.clone(), Participant::Investigator(reviewer.name.clone()));
                prepared.made.push(Made { member, path, branch });
                task
            }
        };
        prepared.reviews.push(pending_review(&reviewer.name, &task, now));
        Ok(())
    }

    /// Records the new reviewers and the reviews asked of them in every item, on a copy of the state that replaces it only
    /// when all of it is recorded.
    fn record_reviews(&mut self, team_id: &TeamId, items: &[ItemId], prepared: &Prepared) -> Result<(), PublishError> {
        let mut next = self.parts.state.clone();
        for made in &prepared.made {
            next.add_reviewer(team_id, made.member.clone())?;
        }
        for id in items {
            let mut team_mut = next.team_mut(team_id).ok_or(PublishError::Lost)?;
            let mut item = team_mut.item_mut(*id).ok_or(PublishError::Lost)?;
            item.ask_reviews(prepared.reviews.clone())?;
        }
        for review in &prepared.reviews {
            next.record_activities(review.requested_at);
        }
        self.parts.state = next;
        Ok(())
    }

    /// Makes the worktree of a new reviewer at `head`, on a branch of its own.
    pub(in crate::daemon::owner) async fn make_worktree(
        &self,
        git: &Git,
        lead: &Lead,
        agent: &AgentName,
        task: &TaskId,
        head: &CommitId,
    ) -> Result<(AbsolutePath, BranchName), PublishError> {
        let path = self.parts.store.home().worktree_dir(&lead.repo, task);
        let text = path.to_str().ok_or_else(|| PublishError::Path {
            path: path.clone(),
            source: None,
        })?;
        let worktree = AbsolutePath::from_str(text).map_err(|source| PublishError::Path {
            path: path.clone(),
            source: Some(source),
        })?;
        let branch = task_branch(agent, task)?;
        git.worktree_add(
            &worktree,
            &WorktreeBranch::New {
                branch: branch.clone(),
                start: Revision::Commit(head.clone()),
            },
        )
        .await?;
        crate::bus_identity::record_created(self.parts.store.home(), worktree.as_path());
        Ok((worktree, branch))
    }

    /// Removes the worktrees and branches `made` of reviewers that could not be asked; what cannot be removed is told.
    pub(super) async fn undo(&self, git: &Git, made: &[Made]) {
        for gone in made {
            let task = gone.member.task();
            if let Err(error) = git
                .worktree_remove(&gone.path, agent_runtime::git::RemoveMode::Force)
                .await
            {
                tracing::warn!(
                    event = LogEvent::GitCallFailed.as_str(),
                    task = %task,
                    error = %error_chain(&error),
                    "the worktree of a reviewer that was not asked cannot be removed"
                );
            }
            if let Err(error) = git
                .branch_delete(&gone.branch, agent_runtime::git::DeleteMode::Force)
                .await
            {
                tracing::warn!(
                    event = LogEvent::GitCallFailed.as_str(),
                    task = %task,
                    error = %error_chain(&error),
                    "the branch of a reviewer that was not asked cannot be removed"
                );
            }
        }
    }

    /// Hands the reviews that were asked of reviewers that wait to the reviewers: the task is queued, and its prompt tells
    /// what it is to review.
    pub(super) fn deliver_reviews(&mut self, team_id: &TeamId, look: &mut Look) -> Result<(), OwnerError> {
        let Some(team) = self.parts.state.team(team_id) else {
            return Ok(());
        };
        for task in review_deliveries(team) {
            self.release(&task, Why::Review, look)?;
        }
        Ok(())
    }

    /// Asks again, after a restart, every reviewer whose report of a pending review was not taken.
    ///
    /// # Errors
    /// [`OwnerError`] when the state is inconsistent or cannot be saved.
    pub(in crate::daemon::owner) async fn ask_unanswered_reviews(&mut self) -> Result<(), OwnerError> {
        let asked: Vec<(TeamId, Vec<TaskId>)> = self
            .parts
            .state
            .teams()
            .iter()
            .map(|team| (team.id().clone(), crate::daemon::merge::unanswered_reviews(team)))
            .filter(|(_, tasks)| !tasks.is_empty())
            .collect();
        for (team, tasks) in asked {
            let mut look = Look::default();
            for task in tasks {
                self.release(&task, Why::Review, &mut look)?;
            }
            self.finish_look(&team, look).await?;
        }
        Ok(())
    }
}

/// A new reviewer with the worktree and the branch that were made for it.
pub(super) struct Made {
    /// The reviewer's task.
    member: Member,
    /// Its worktree.
    path: AbsolutePath,
    /// Its branch.
    branch: BranchName,
}

/// What is ready for the reviews of a pull request: the reviews, and the reviewers that were made.
#[derive(Default)]
pub(super) struct Prepared {
    /// The reviews asked.
    reviews: Vec<Review>,
    /// The new reviewers.
    made: Vec<Made>,
}

impl Prepared {
    /// The reviews asked.
    pub(super) fn reviews(&self) -> &[Review] {
        &self.reviews
    }

    /// The new reviewers with what was made for them.
    pub(super) fn made(&self) -> &[Made] {
        &self.made
    }

    /// The tasks of the new reviewers.
    pub(super) fn members(&self) -> impl Iterator<Item = &Member> {
        self.made.iter().map(|made| &made.member)
    }
}
