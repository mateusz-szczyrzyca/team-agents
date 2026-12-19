//! The owner's side of rounds: a round is opened when its item is first given to a member (or when a team starts on a
//! list without items), closed when its item is merged or approved, or abandoned when its team is stopped or ends
//! without it; and every run names the rounds it works for from the moment it starts.
//!
//! What is decided is in `agent_core::decide::round::rounds_of_run` and in the checks of the state; this records it, in
//! the state and in the events, so that a daemon that restarts goes on with the same rounds.

use agent_core::decide::round::{RunStart, TaskRounds, rounds_of_run};
use agent_core::history::HistoryEvent;
use agent_core::ids::{ItemId, RoundId, TaskId, TeamId};
use agent_core::kinds::Role;
use agent_core::log::LogEvent;
use agent_core::protocol::EventKind;
use agent_core::state::{
    ItemPhase, Member, Participant, ReviewOutcome, RoundEnd, SecurityState, State, Team, Timestamp,
};
use agent_core::status::TaskStatus;

use super::start::assigned_item;
use super::teams::Look;
use super::{Owner, OwnerError};
use crate::daemon::team::Why;

/// The rounds the run of `task` is to work for when it starts because of `why` (none: the plain continuation of the
/// task), as the state says.
///
/// A follow-up run records only open rounds: if previous rounds closed while waiting, a member takes its item's current
/// round, and a coordinator always records every round open in the team.
///
/// # Errors
/// [`OwnerError::LostTask`] when the task is not in the state.
pub(super) fn rounds_for(state: &State, task: &TaskId, why: Option<&Why>) -> Result<Vec<RoundId>, OwnerError> {
    let found = state
        .find_task(task)
        .ok_or_else(|| OwnerError::LostTask { task: task.clone() })?;
    let (team, role, member) = (found.team, found.role, found.member);
    if let Some(item) = agent_core::decide::fix::current_fix(team, member.agent().name())
        && let Some(round) = team.round_of(item)
    {
        return Ok(vec![round.id().clone()]);
    }
    let open: Vec<RoundId> = team.open_rounds().map(|round| round.id().clone()).collect();
    let previous: Vec<RoundId> = member
        .runs()
        .last()
        .map(|run| run.rounds().to_vec())
        .unwrap_or_default();
    // What a follow-up run goes on with: the previous rounds that have not closed since.
    let still_open: Vec<RoundId> = previous.iter().filter(|round| open.contains(round)).cloned().collect();
    let asked_by: Vec<RoundId> = match why {
        Some(Why::Delegated(request)) => requester_rounds(team, &request.from_task),
        _ => Vec::new(),
    };
    let reviewed = reviewed_round(team, task);
    let checked = security_round(team, task);
    let goes_on = !member.runs().is_empty();
    let start = match why {
        Some(Why::Delegated(_)) => RunStart::Request { asked_by: &asked_by },
        Some(Why::Review | Why::VerdictMissing | Why::ReviewFormat(_)) => RunStart::Review {
            round: reviewed.as_ref(),
        },
        // A checker is asked about the item whose approved pull request its check is for: it runs in that round.
        Some(Why::Security | Why::SecurityReport(_)) => RunStart::Review {
            round: checked.as_ref(),
        },
        // A reviewer's task is made when its review is asked: its first run is that review, with no reason given.
        None if role == Role::Reviewer && !goes_on => RunStart::Review {
            round: reviewed.as_ref(),
        },
        // A saved recovery queues fresh work; its in-memory Assigned reason does not survive a restart.
        None if previous.iter().any(|round| {
            team.round(round)
                .is_some_and(|round| round.delivery_closed_at().is_some())
        }) =>
        {
            RunStart::Work
        }
        Some(
            Why::FixPass
            | Why::MergeConflict
            | Why::AskHuman
            | Why::Checks
            | Why::Gate(_)
            | Why::Asleep(_)
            | Why::NoStatus
            | Why::CommitOrder { .. },
        )
        | None
            if goes_on =>
        {
            if role == Role::Coordinator || still_open.is_empty() {
                RunStart::Work
            } else {
                RunStart::Continuation { previous: &still_open }
            }
        }
        Some(
            Why::Woken
            | Why::Assigned(_)
            | Why::FixPass
            | Why::MergeConflict
            | Why::AskHuman
            | Why::Checks
            | Why::Gate(_)
            | Why::Asleep(_)
            | Why::NoStatus
            | Why::CommitOrder { .. },
        )
        | None => RunStart::Work,
    };
    let item = member_item_round(team, role, member.agent());
    let rounds = rounds_of_run(
        role,
        start,
        &TaskRounds {
            item: item.as_ref(),
            open: &open,
        },
    );
    if item.is_none() {
        let waiting = waiting_item_rounds(team, role, member);
        if !waiting.is_empty() {
            return Ok(waiting);
        }
    }
    Ok(rounds)
}

/// The open rounds a member already worked for and whose item now waits for review or merge: a member woken while its
/// item is in review or approved still works for the round its earlier run recorded, though no phase assigns it an item
/// then. Empty for a role whose rounds are not its item's.
fn waiting_item_rounds(team: &Team, role: Role, member: &Member) -> Vec<RoundId> {
    if !matches!(role, Role::Member | Role::Solo) {
        return Vec::new();
    }
    let mut rounds: Vec<RoundId> = Vec::new();
    for run in member.runs() {
        for id in run.rounds() {
            if rounds.contains(id) || !round_waits_for_review(team, id) {
                continue;
            }
            rounds.push(id.clone());
        }
    }
    rounds
}

/// Whether round `id` is open and its item is in review or approved.
fn round_waits_for_review(team: &Team, id: &RoundId) -> bool {
    team.round(id).is_some_and(|round| {
        round.is_open()
            && round.item().is_some_and(|item| {
                team.item(item).is_some_and(|progress| {
                    matches!(
                        progress.phase(),
                        ItemPhase::InReview { .. } | ItemPhase::Approved { .. }
                    )
                })
            })
    })
}

/// The rounds the latest run of `requester`, a task of `team`, works for: the rounds a worker asked by it works for.
fn requester_rounds(team: &Team, requester: &TaskId) -> Vec<RoundId> {
    team.find(requester)
        .and_then(|(_, member)| member.runs().last().map(|run| run.rounds().to_vec()))
        .unwrap_or_default()
}

/// The round of the pull request that the reviewer task `task` has a review pending of.
/// The round of the item whose security check `task` is running, the round the checker works for; none when no
/// running check of the team is its.
fn security_round(team: &Team, task: &TaskId) -> Option<RoundId> {
    team.items().iter().find_map(|progress| {
        let check = progress.security.as_ref()?;
        (check.task.as_ref() == Some(task) && check.state == SecurityState::Running)
            .then(|| team.round_of(progress.id()).map(|round| round.id().clone()))
            .flatten()
    })
}

fn reviewed_round(team: &Team, task: &TaskId) -> Option<RoundId> {
    if let Some((id, _, _)) = crate::daemon::review::pending_opinion(team, task) {
        return team.round_of(id).map(|round| round.id().clone());
    }
    team.items().iter().find_map(|progress| {
        let ItemPhase::InReview { reviews, .. } = progress.phase() else {
            return None;
        };
        reviews
            .iter()
            .any(|review| review.task == *task && matches!(review.outcome, ReviewOutcome::Pending))
            .then(|| team.round_of(progress.id()).map(|round| round.id().clone()))
            .flatten()
    })
}

/// The round of the item that the participant `participant`, who has `role` in `team`, works on, if it has one. A solo
/// agent on a list without items does the whole work, which is the one round the team has.
fn member_item_round(team: &Team, role: Role, participant: &Participant) -> Option<RoundId> {
    if role == Role::Solo && team.items().is_empty() {
        return team.rounds().first().map(|round| round.id().clone());
    }
    let item = assigned_item(team, participant)?;
    team.round_of(item.id).map(|round| round.id().clone())
}

impl Owner {
    /// A round ID that no round of the state has.
    fn fresh_round_id(&mut self) -> Result<RoundId, OwnerError> {
        for _ in 0..ID_ATTEMPTS {
            let id = RoundId::generate(&self.parts.clock, &mut self.parts.rng)?;
            if self.parts.state.find_round(&id).is_none() {
                return Ok(id);
            }
        }
        Err(OwnerError::NoFreeRoundId)
    }

    /// Reopens the abandoned rounds of `items` in `team` that the state accepts, keeping their IDs and opening times.
    /// Rounds of other items stay abandoned: a resume or an assignment reopens only the rounds it serves.
    ///
    /// # Errors
    /// [`OwnerError`] when the team is absent or the state refuses a reopening it had selected.
    pub(super) fn reopen_abandoned_rounds(
        &mut self,
        team: &TeamId,
        items: &[ItemId],
        now: Timestamp,
        look: &mut Look,
    ) -> Result<(), OwnerError> {
        let reopened = {
            let mut found = self
                .parts
                .state
                .team_mut(team)
                .ok_or_else(|| OwnerError::LostTeam { team: team.clone() })?;
            found
                .reopen_eligible(items, now)
                .map_err(|source| OwnerError::ReopenRounds {
                    team: team.clone(),
                    source,
                })?
        };
        for round in reopened {
            let item = self
                .parts
                .state
                .team(team)
                .and_then(|found| found.round(&round))
                .and_then(agent_core::state::Round::item)
                .ok_or_else(|| OwnerError::ReopenRounds {
                    team: team.clone(),
                    source: agent_core::state::ReopenRoundError::NotWorking { round: round.clone() },
                })?;
            self.record_round(team, &round);
            look.events.push(EventKind::RoundOpened {
                team: team.clone(),
                round: round.clone(),
                item: Some(item),
            });
            look.changed = true;
            let span = tracing::error_span!("round", team = %team, rounds = %round);
            let _entered = span.enter();
            tracing::info!(event = LogEvent::RoundChanged.as_str(), team = %team,
                round = %round, change = "reopened", %item, "an abandoned round is reopened");
        }
        Ok(())
    }

    /// Opens an item's first round or reopens its eligible abandoned round, recording the change in `look`.
    ///
    /// # Errors
    /// [`OwnerError`] when the state refuses the round.
    pub(super) fn open_item_round(
        &mut self,
        team: &TeamId,
        item: ItemId,
        now: Timestamp,
        look: &mut Look,
    ) -> Result<(), OwnerError> {
        self.reopen_abandoned_rounds(team, &[item], now, look)?;
        let found = self
            .parts
            .state
            .team(team)
            .ok_or_else(|| OwnerError::LostTeam { team: team.clone() })?;
        if found
            .round_of(item)
            .is_some_and(|round| round.is_open() || found.next_part(item).is_none())
        {
            return Ok(());
        }
        self.open_round(team, Some(item), now, look)
    }

    /// Opens a round of `team` for `item` — none: the whole work of a team whose list has no items.
    pub(super) fn open_round(
        &mut self,
        team: &TeamId,
        item: Option<ItemId>,
        now: Timestamp,
        look: &mut Look,
    ) -> Result<(), OwnerError> {
        let round = self.fresh_round_id()?;
        self.parts
            .state
            .open_round(team, round.clone(), item, now)
            .map_err(|source| OwnerError::OpenRound {
                team: team.clone(),
                source,
            })?;
        self.record_round(team, &round);
        look.events.push(EventKind::RoundOpened {
            team: team.clone(),
            round: round.clone(),
            item,
        });
        look.changed = true;
        let span = tracing::error_span!("round", team = %team, rounds = %round);
        let _entered = span.enter();
        tracing::info!(
            event = LogEvent::RoundChanged.as_str(),
            team = %team,
            round = %round,
            change = "opened",
            ?item,
            "a round is opened"
        );
        Ok(())
    }

    /// The round of `item` of `team`.
    ///
    /// # Errors
    /// [`OwnerError::LostRound`] when the item has none.
    pub(super) fn round_of_item(&self, team: &TeamId, item: ItemId) -> Result<RoundId, OwnerError> {
        self.parts
            .state
            .team(team)
            .and_then(|found| found.round_of(item))
            .map(|round| round.id().clone())
            .ok_or_else(|| OwnerError::LostRound {
                team: team.clone(),
                item,
            })
    }

    /// Closes the round of `item` of `team` as `how` when it is open, and says so in `look`. A round that is closed
    /// already — abandoned when its team was stopped, then resumed — stays as it is.
    ///
    /// # Errors
    /// [`OwnerError`] when the state refuses the ending.
    pub(super) fn close_item_round(
        &mut self,
        team: &TeamId,
        item: ItemId,
        how: RoundEnd,
        now: Timestamp,
        look: &mut Look,
    ) -> Result<(), OwnerError> {
        let open = self
            .parts
            .state
            .team(team)
            .and_then(|found| found.round_of(item))
            .filter(|round| round.is_open())
            .filter(|round| how != RoundEnd::Approved || round.part().is_none())
            .map(|round| round.id().clone());
        match open {
            Some(round) => self.close_round(team, &round, Some(item), how, now, look),
            None => Ok(()),
        }
    }

    /// Closes the round `round` of `team` — of `item`, if it has one — as `how` and says so in `look`.
    fn close_round(
        &mut self,
        team: &TeamId,
        round: &RoundId,
        item: Option<ItemId>,
        how: RoundEnd,
        now: Timestamp,
        look: &mut Look,
    ) -> Result<(), OwnerError> {
        self.parts
            .state
            .close_round(round, now, how)
            .map_err(|source| OwnerError::CloseRound {
                round: round.clone(),
                source,
            })?;
        self.record_event_at(
            now,
            team,
            vec![round.clone()],
            HistoryEvent::RoundClosed {
                round: round.clone(),
                end: how,
            },
        );
        look.events.push(EventKind::RoundClosed {
            team: team.clone(),
            round: round.clone(),
            item,
            how,
        });
        look.changed = true;
        if how == RoundEnd::Merged {
            self.merged_unpruned.push((team.clone(), round.clone()));
        }
        self.cleanup_round_targets(team, round);
        let span = tracing::error_span!("round", team = %team, rounds = %round);
        let _entered = span.enter();
        tracing::info!(
            event = LogEvent::RoundChanged.as_str(),
            team = %team,
            round = %round,
            change = "closed",
            ?how,
            "a round is closed"
        );
        Ok(())
    }

    /// Abandons every round of `team` that is open: its team was stopped or ended without them.
    ///
    /// # Errors
    /// [`OwnerError`] when the state refuses an ending.
    pub(super) fn abandon_open_rounds(
        &mut self,
        team: &TeamId,
        now: Timestamp,
        look: &mut Look,
    ) -> Result<(), OwnerError> {
        let open = open_rounds_of(&self.parts.state, team)?;
        for (round, item) in open {
            self.close_round(team, &round, item, RoundEnd::Abandoned, now, look)?;
        }
        Ok(())
    }
}

/// The rounds of `team` that are open, oldest first, each with its item (none for the whole work of a team whose list has
/// no items).
///
/// # Errors
/// [`OwnerError::LostTeam`] when the team is not in the state.
fn open_rounds_of(state: &State, team: &TeamId) -> Result<Vec<(RoundId, Option<ItemId>)>, OwnerError> {
    let found = state
        .team(team)
        .ok_or_else(|| OwnerError::LostTeam { team: team.clone() })?;
    Ok(found
        .open_rounds()
        .map(|round| (round.id().clone(), round.item()))
        .collect())
}

/// How many round IDs are drawn before the owner gives up: two IDs of one second differ in four characters drawn at
/// random, so a second draw is all but certain to be free.
const ID_ATTEMPTS: usize = 8;

/// Whether every task of the crew of `team` is stopped, failed or done: the team has nobody left to work, which is what a
/// stop of the human leaves it.
pub(super) fn is_stopped(team: &Team) -> bool {
    team.crew().roster().into_iter().all(|(_, member)| {
        matches!(
            member.status(),
            TaskStatus::Stopped | TaskStatus::Failed | TaskStatus::Done
        )
    })
}

#[cfg(test)]
mod tests;
