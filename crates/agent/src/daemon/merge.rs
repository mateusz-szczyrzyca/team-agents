//! The round of a pull request after it is open: where it is, what a review's verdict leads to, what the team and the
//! reviewers are waiting to be told, and the merge.
//!
//! The round machine of `agent_core::decide::round` decides; nothing is kept of it besides the state of the items. Where
//! a round is, is worked out again from the items' phases, the reviews they carry and the runs and questions of the
//! tasks, so that a daemon that restarts goes on where it was. The owner carries out what is decided
//! (`owner/rounds.rs`).

use std::num::NonZeroU32;

use agent_core::decide::round::{RoundAction, RoundError, RoundEvent, RoundPolicy, RoundState, Stage, Step};
use agent_core::ids::{InvestigatorName, ItemId, TaskId};
use agent_core::state::{
    ItemPhase, ItemProgress, Member, PhaseKind, PrNumber, PullRequest, Review, ReviewOutcome, Run, Team, Timestamp,
};
use agent_core::status::{ReviewVerdict, TaskStatus};

/// What follows a verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Next {
    /// The other review is not in yet: an approval and a request for changes both wait for it.
    Wait,
    /// Both approve: the harness merges the pull request.
    Merge,
    /// Both approve and the team does not merge by itself: the human is told.
    HandToHuman,
    /// A reviewer asked for changes: the lead gets a fix pass.
    FixPass {
        /// Which fix pass this is, counted from 1.
        pass: NonZeroU32,
    },
    /// A reviewer asked for changes and the fix passes are used up: the human is asked.
    AskHuman,
}

/// The round machine answered with an action that a verdict cannot lead to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a verdict cannot lead to the action {action:?}")]
pub(super) struct Unexpected {
    /// The action.
    pub(super) action: RoundAction,
}

/// Why a verdict cannot be applied to an item.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(super) enum VerdictError {
    /// The item is not in review.
    #[error("item {item} is {phase}: only an item in review is given a verdict")]
    NotInReview {
        /// The item.
        item: ItemId,
        /// Its phase.
        phase: PhaseKind,
    },
    /// The round does not take the verdict.
    #[error("the round does not take the verdict")]
    Round(#[from] RoundError),
    /// The round answered with an action a verdict does not lead to.
    #[error("the round answered with an unexpected action")]
    Unexpected(#[from] Unexpected),
}

/// The items of `team` that share the pull request `pr` and are in review, being fixed or approved, in the order of
/// the list.
pub(super) fn items_of(team: &Team, pr: PrNumber) -> Vec<ItemId> {
    team.items()
        .iter()
        .filter(|progress| match progress.phase() {
            ItemPhase::InReview { pr: open, .. }
            | ItemPhase::Fixing { pr: open, .. }
            | ItemPhase::Approved { pr: open, .. } => open.number == pr,
            ItemPhase::Pending | ItemPhase::InProgress { .. } | ItemPhase::Done { .. } => false,
        })
        .map(ItemProgress::id)
        .collect()
}

/// The fix passes of the pull request `progress` is on: the most that any of its items in `team` has had. An item that
/// joined a fix pass has no pass of its own for it, and it takes the pull request's ledger, whose fix responses and
/// fixes are kept by the pull request's pass. An item without a pull request counts its own passes.
pub(super) fn pull_passes(team: &Team, progress: &ItemProgress) -> u32 {
    let own = progress.fix_passes().len();
    let Some(pr) = pull_of(progress) else {
        return count(own);
    };
    let most = team
        .items()
        .iter()
        .filter(|item| pull_of(item) == Some(pr))
        .map(|item| item.fix_passes().len())
        .max()
        .map_or(own, |most| most.max(own));
    count(most)
}

/// The pull request an item is reviewed, fixed or approved on; `None` before it has one and after it is done.
pub(super) fn pull_of(progress: &ItemProgress) -> Option<PrNumber> {
    match progress.phase() {
        ItemPhase::InReview { pr, .. } | ItemPhase::Fixing { pr, .. } | ItemPhase::Approved { pr, .. } => {
            Some(pr.number)
        }
        ItemPhase::Pending | ItemPhase::InProgress { .. } | ItemPhase::Done { .. } => None,
    }
}

/// The pull request named when this fix run started, even if another fix is current now.
pub(super) fn fix_run_pull(team: &Team, run: &Run) -> Option<PrNumber> {
    let [round] = run.rounds() else {
        return None;
    };
    team.round(round)
        .and_then(agent_core::state::Round::item)
        .and_then(|item| team.item(item))
        .and_then(pull_of)
}

/// Where the round of `progress` is, as the round machine knows it; `None` for an item that has no pull request or is
/// done.
pub(super) fn round_state(progress: &ItemProgress) -> Option<RoundState> {
    let passes = count(progress.review_requested_fix_passes());
    match progress.phase() {
        // A request for changes with every review in and the item still in review is one the fix passes could not take:
        // while a review is pending, the pass is not decided.
        ItemPhase::InReview { pr, reviews } => Some(if decided_for_changes(reviews) {
            RoundState::AskingHuman { pr: pr.number, passes }
        } else {
            RoundState::InReview {
                pr: pr.number,
                passes,
                approvals: reviews
                    .iter()
                    .filter(|review| approved(review))
                    .map(|review| review.reviewer.clone())
                    .collect(),
                changes: reviews
                    .iter()
                    .filter(|review| asked_for_changes(review))
                    .map(|review| review.reviewer.clone())
                    .collect(),
            }
        }),
        ItemPhase::Approved { pr, .. } => Some(RoundState::Approved { pr: pr.number }),
        ItemPhase::Fixing { pr, .. } => Some(RoundState::MemberWork {
            stage: Stage::Fixing {
                pr: pr.number,
                // A fixing item has a fix pass behind it, which reading the state checks: the pass is the last one.
                pass: NonZeroU32::MIN.saturating_add(count(progress.fix_passes().len()).saturating_sub(1)),
            },
        }),
        ItemPhase::Pending | ItemPhase::InProgress { .. } | ItemPhase::Done { .. } => None,
    }
}

/// A number of fix passes as the round machine counts them; a count that does not fit saturates, which no item reaches:
/// every fix pass is a review pass.
pub(super) fn count(passes: usize) -> u32 {
    u32::try_from(passes).unwrap_or(u32::MAX)
}

/// Whether `review` is a submitted approval.
fn approved(review: &Review) -> bool {
    matches!(
        review.outcome,
        ReviewOutcome::Submitted {
            verdict: ReviewVerdict::Approve,
            ..
        }
    )
}

/// When `review` was submitted, regardless of its verdict; `None` while pending.
fn submitted_at(review: &Review) -> Option<Timestamp> {
    match review.outcome {
        ReviewOutcome::Submitted { at, .. } => Some(at),
        ReviewOutcome::Pending => None,
    }
}

/// When `review` asked for changes; `None` for any other review.
fn changes_requested_at(review: &Review) -> Option<Timestamp> {
    match review.outcome {
        ReviewOutcome::Submitted {
            verdict: ReviewVerdict::RequestChanges,
            at,
        } => Some(at),
        ReviewOutcome::Submitted {
            verdict: ReviewVerdict::Approve,
            ..
        }
        | ReviewOutcome::Pending => None,
    }
}

/// Whether `review` is a submitted request for changes.
fn asked_for_changes(review: &Review) -> bool {
    changes_requested_at(review).is_some()
}

/// Whether the review pass `reviews` is decided for changes: a reviewer asked for them and no review is pending.
fn decided_for_changes(reviews: &[Review]) -> bool {
    reviews.iter().any(asked_for_changes)
        && !reviews
            .iter()
            .any(|review| matches!(review.outcome, ReviewOutcome::Pending))
}

/// What the action of the round machine means for the daemon after a verdict.
///
/// # Errors
/// [`Unexpected`] for an action that a verdict does not lead to.
pub(super) fn next_of(step: &Step) -> Result<Next, Unexpected> {
    match step.action {
        RoundAction::AwaitReviews => Ok(Next::Wait),
        RoundAction::Merge => Ok(Next::Merge),
        RoundAction::HandToHuman => Ok(Next::HandToHuman),
        RoundAction::StartFixPass { pass } => Ok(Next::FixPass { pass }),
        RoundAction::AskHuman => Ok(Next::AskHuman),
        action @ (RoundAction::IntegrateBranch
        | RoundAction::FixGate
        | RoundAction::PublishPullRequest
        | RoundAction::RequestReviews
        | RoundAction::CompleteItem) => Err(Unexpected { action }),
    }
}

/// What follows the verdict `verdict` of `reviewer` on the item `progress`, which is in review.
///
/// # Errors
/// [`VerdictError`].
pub(super) fn after_verdict(
    progress: &ItemProgress,
    reviewer: &InvestigatorName,
    verdict: ReviewVerdict,
    policy: RoundPolicy,
) -> Result<Next, VerdictError> {
    let phase = progress.phase().kind();
    let state = round_state(progress)
        .filter(|_| phase == PhaseKind::InReview)
        .ok_or(VerdictError::NotInReview {
            item: progress.id(),
            phase,
        })?;
    let event = RoundEvent::ReviewSubmitted {
        reviewer: reviewer.clone(),
        verdict,
    };
    let required = progress
        .findings()
        .and_then(agent_core::state::Findings::review_count)
        .unwrap_or_default();
    let extra = progress
        .findings()
        .and_then(|ledger| ledger.verification())
        .map_or(0, |context| context.extra_fix_passes);
    let policy = RoundPolicy {
        fix_passes: policy.fix_passes.saturating_add(extra),
        ..policy
    };
    Ok(next_of(&state.transition_with_reviews(&event, policy, required)?)?)
}

/// What follows the human's answer about the item `progress`, which waits for it after a request for changes that the
/// fix passes could not take: the first pass of the renewed allowance, or waiting when it is zero.
///
/// # Errors
/// [`VerdictError`].
pub(super) fn after_answer(progress: &ItemProgress, policy: RoundPolicy) -> Result<Next, VerdictError> {
    let phase = progress.phase().kind();
    let state = round_state(progress)
        .filter(|_| phase == PhaseKind::InReview)
        .ok_or(VerdictError::NotInReview {
            item: progress.id(),
            phase,
        })?;
    let next = next_of(&state.transition(&RoundEvent::HumanAnswered, policy)?)?;
    if policy.fix_passes == 0 && progress.findings().and_then(|ledger| ledger.verification()).is_some() {
        return Ok(Next::Wait);
    }
    Ok(next)
}

/// A pull request whose reviewers still ask for changes when the fix passes are used up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Exhausted {
    /// The pull request.
    pub(super) pr: PullRequest,
    /// Its items, in the order of the list.
    pub(super) items: Vec<ItemId>,
    /// The fix passes it has had.
    pub(super) passes: u32,
    /// When the last request for changes came.
    pub(super) requested_at: Timestamp,
}

/// The pull requests of `team` that wait for the human: an item in review that a reviewer sent back, with every review
/// of the pass in.
pub(super) fn exhausted(team: &Team) -> Vec<Exhausted> {
    let mut found: Vec<Exhausted> = Vec::new();
    for progress in team.items() {
        let ItemPhase::InReview { pr, reviews } = progress.phase() else {
            continue;
        };
        if !decided_for_changes(reviews) {
            continue;
        }
        let Some(requested_at) = reviews.iter().filter_map(changes_requested_at).max() else {
            continue;
        };
        match found.iter_mut().find(|known| known.pr.number == pr.number) {
            Some(known) => {
                known.items.push(progress.id());
                known.requested_at = known.requested_at.max(requested_at);
            }
            None => found.push(Exhausted {
                pr: pr.clone(),
                items: vec![progress.id()],
                passes: count(progress.review_requested_fix_passes()),
                requested_at,
            }),
        }
    }
    found
}

/// What the human has said to a question put since `since`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Decision {
    /// No question was put since.
    Ask,
    /// A question was put and is open.
    Waiting,
    /// A question was put and is answered.
    Answered,
}

/// The state of the human's decision in the questions of `lead` since `since`.
pub(super) fn decision(lead: &Member, since: Timestamp) -> Decision {
    match lead
        .questions()
        .iter()
        .rev()
        .find(|question| question.asked_at() >= since)
    {
        None => Decision::Ask,
        Some(question) if question.is_open() => Decision::Waiting,
        Some(_) => Decision::Answered,
    }
}

/// Whether `member` started a run at or after `time`: what it was told then was told in that run.
pub(super) fn ran_since(member: &Member, time: Timestamp) -> bool {
    member.runs().last().is_some_and(|run| run.started_at() >= time)
}

/// Whether `member` started a run in a second after `time`: unlike [`ran_since`], a run of the same whole second does not
/// count, since it may have started before `time`.
fn ran_after(member: &Member, time: Timestamp) -> bool {
    member.runs().last().is_some_and(|run| run.started_at() > time)
}

/// Whether a run delivered this item's fix request, retaining the single-PR inference for old runs.
fn ran_for_fix(team: &Team, member: &Member, item: &ItemProgress, since: Timestamp) -> bool {
    let Some(pr) = pull_of(item) else {
        return false;
    };
    let ambiguous = team
        .items()
        .iter()
        .any(|other| !other.fix_passes().is_empty() && pull_of(other) != Some(pr));
    member.runs().iter().filter(|run| run.started_at() >= since).any(|run| {
        if run.rounds().is_empty() {
            // An older run without a round binding cannot identify its PR when fixes overlap.
            !ambiguous
        } else {
            fix_run_pull(team, run) == Some(pr)
        }
    })
}

/// The task of an assigned fixer that waits and has not received its selected fix request in a run.
pub(super) fn fix_delivery(team: &Team) -> Option<TaskId> {
    team.crew().roster().iter().find_map(|(_, member)| {
        if member.status() != TaskStatus::Waiting {
            return None;
        }
        let item = team.item(agent_core::decide::fix::current_fix(team, member.agent().name())?)?;
        let requested = match item.active_base_gate_fix() {
            Some(cause) => cause.requested_at,
            None => item
                .fix_passes()
                .last()?
                .requested_by
                .iter()
                .filter_map(submitted_at)
                .max()?,
        };
        // Another PR's run cannot deliver this pass, even when both requests predate it.
        if item.active_base_gate_fix().is_none()
            && item
                .findings()
                .and_then(|ledger| ledger.verification())
                .is_some_and(|context| context.lead_message.is_none())
        {
            return Some(member.task().clone());
        }
        (!ran_for_fix(team, member, item, requested)).then(|| member.task().clone())
    })
}

/// The review tasks of `team` that wait for a review to be asked of them: a review is pending, the task waits and has
/// not started a run since the review was asked.
pub(super) fn review_deliveries(team: &Team) -> Vec<TaskId> {
    team.reviewers()
        .iter()
        .filter(|member| member.status() == TaskStatus::Waiting)
        .filter(|member| asked_at(team, member.task()).is_some_and(|asked| !ran_since(member, asked)))
        .map(|member| member.task().clone())
        .collect()
}

/// The reviewers of `team` that wait with a review pending which they already ran for: their report was not taken —
/// the daemon stopped before or while taking it, or sent it back as often as it may. After a restart they are asked
/// again.
pub(super) fn unanswered_reviews(team: &Team) -> Vec<TaskId> {
    team.reviewers()
        .iter()
        .filter(|member| member.status() == TaskStatus::Waiting)
        .filter(|member| asked_at(team, member.task()).is_some_and(|asked| ran_since(member, asked)))
        .map(|member| member.task().clone())
        .collect()
}

/// Whether the reviewer `task` has a review pending in `team`.
pub(super) fn review_asked(team: &Team, task: &TaskId) -> bool {
    asked_at(team, task).is_some()
}

/// When the review of the task `task` that is pending was asked; the latest, for a task asked in several items.
fn asked_at(team: &Team, task: &TaskId) -> Option<Timestamp> {
    team.items()
        .iter()
        .filter_map(|progress| match progress.phase() {
            ItemPhase::InReview { reviews, .. } => reviews
                .iter()
                .filter(|review| review.task == *task && matches!(review.outcome, ReviewOutcome::Pending))
                .map(|review| review.requested_at)
                .max(),
            ItemPhase::Pending
            | ItemPhase::InProgress { .. }
            | ItemPhase::Fixing { .. }
            | ItemPhase::Approved { .. }
            | ItemPhase::Done { .. } => None,
        })
        .max()
}

/// What is done about a pull request that waits for the human and has no question yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Asking {
    /// The lead is woken to write the question.
    Wake {
        /// The lead's task.
        lead: TaskId,
        /// The pull request.
        exhausted: Exhausted,
    },
    /// The lead ran since the request for changes and put no question: the human is told directly.
    Notify {
        /// The pull request.
        exhausted: Exhausted,
    },
}

/// What is done about the pull requests of `team` that wait for the human.
pub(super) fn asking(team: &Team) -> Vec<Asking> {
    let roster = team.crew().roster();
    let Some((_, lead)) = roster.first() else {
        return Vec::new();
    };
    if lead.status() != TaskStatus::Waiting {
        return Vec::new();
    }
    exhausted(team)
        .into_iter()
        .filter(|waiting| decision(lead, waiting.requested_at) == Decision::Ask)
        .map(|waiting| {
            // A run that started in the request's own second may have started before it: times are whole seconds,
            // so only a later run counts as told, and a lead woken once too often only asks (#1169).
            if ran_after(lead, waiting.requested_at) {
                Asking::Notify { exhausted: waiting }
            } else {
                Asking::Wake {
                    lead: lead.task().clone(),
                    exhausted: waiting,
                }
            }
        })
        .collect()
}

#[cfg(test)]
mod tests;
