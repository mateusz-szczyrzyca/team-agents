//! Pure selection of the next holder of a lead task.

use crate::ids::{AgentName, TaskId};
use crate::kinds::Role;
use crate::state::{Completion, ItemPhase, Member, State, Team, Timestamp};
use crate::status::TaskStatus;

/// Clock and configured candidates supplied by the caller, without reading configuration or time here.
#[derive(Debug)]
pub struct ShiftLimits<'a> {
    /// Maximum worked minutes per holder; zero disables shifts.
    pub lead_shift_minutes: u32,
    /// Time at which a running lead's work is measured.
    pub now: Timestamp,
    /// Solo-task rotation order from `[replacement] agents`.
    pub replacement_agents: &'a [AgentName],
}

/// Whether a lead should retain its task or give it to another model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShiftCheck {
    /// The task has not reached a shift boundary or is not eligible.
    NotDue,
    /// Work is due to rotate, but every other eligible agent is occupied: it has a run going, or for a solo task it
    /// holds a live task in another team (a stopped, failed or done task there does not occupy it).
    NoneFree,
    /// The next free agent in rotation order.
    To(AgentName),
}

/// [`shift_target`] that never picks an agent of `unavailable`: those the daemon gives nothing new, as their account is
/// paused or held. The caller passes the daemon's list of agents that take nothing new at `limits.now`.
#[must_use]
pub fn shift_target_except(
    task: &TaskId,
    team: &Team,
    state: &State,
    limits: &ShiftLimits<'_>,
    unavailable: &[AgentName],
) -> ShiftCheck {
    choose(task, team, state, limits, unavailable)
}

/// Chooses a lead's next holder without mutating state or consulting a clock.
///
/// For a solo task, an agent is taken by another team only while it holds a live task there: queued, running, waiting, asking or paused.
#[must_use]
pub fn shift_target(task: &TaskId, team: &Team, state: &State, limits: &ShiftLimits<'_>) -> ShiftCheck {
    choose(task, team, state, limits, &[])
}

/// The choice of [`shift_target`], skipping every agent of `unavailable` as it skips one its provider refused.
fn choose(
    task: &TaskId,
    team: &Team,
    state: &State,
    limits: &ShiftLimits<'_>,
    unavailable: &[AgentName],
) -> ShiftCheck {
    let Some((role, lead)) = team.find(task) else {
        return ShiftCheck::NotDue;
    };
    if limits.lead_shift_minutes == 0
        || !matches!(role, Role::Solo | Role::Coordinator)
        || matches!(
            lead.status(),
            TaskStatus::Done | TaskStatus::Paused | TaskStatus::Stopped | TaskStatus::Failed
        )
        || worked_secs(lead, limits.now) < u64::from(limits.lead_shift_minutes) * 60
        || !has_pull_request(lead, team)
    {
        return ShiftCheck::NotDue;
    }
    let solo = role == Role::Solo;
    let order = if solo {
        limits.replacement_agents.to_vec()
    } else {
        team_order(team)
    };
    let holder = lead.agent().agent_name();
    let start = order.iter().position(|name| *name == holder).map_or(0, |i| i + 1);
    for candidate in order.iter().cycle().skip(start).take(order.len()) {
        if *candidate == holder
            || state.refused_at(candidate, limits.now)
            || unavailable.contains(candidate)
            || (solo
                && team
                    .crew()
                    .roster()
                    .into_iter()
                    .map(|(_, member)| member)
                    .chain(team.reviewers())
                    .any(|member| member.agent().agent_name() == *candidate))
        {
            continue;
        }
        let unavailable = std::iter::once(team)
            .chain(state.teams().iter().filter(|other| other.id() != team.id()))
            .any(|other| {
                let roster = other.crew().roster();
                let holds = |member: &&Member| member.agent().agent_name() == *candidate;
                let busy = roster
                    .iter()
                    .map(|(_, member)| *member)
                    .chain(other.reviewers())
                    .any(|member| holds(&member) && member.current_run().is_some());
                let inactive = other.id() == team.id()
                    && roster.iter().any(|(_, member)| {
                        holds(member)
                            && matches!(
                                member.status(),
                                TaskStatus::Questions | TaskStatus::Paused | TaskStatus::Stopped | TaskStatus::Failed
                            )
                    });
                let open_team = solo && other.id() != team.id() && holds_live_task(other, candidate);
                busy || inactive || open_team
            });
        if !unavailable {
            return ShiftCheck::To(candidate.clone());
        }
    }
    ShiftCheck::NoneFree
}

/// Whether `agent` holds a task of `team`'s roster that still claims it: queued, running, waiting, asking or paused.
///
/// A stopped, failed or done task does not use its agent, so it does not keep the agent from a shift elsewhere (#408).
fn holds_live_task(team: &Team, agent: &AgentName) -> bool {
    team.crew().roster().into_iter().any(|(_, member)| {
        member.agent().agent_name() == *agent
            && match member.status() {
                TaskStatus::Queued
                | TaskStatus::Running
                | TaskStatus::Waiting
                | TaskStatus::Questions
                | TaskStatus::Paused => true,
                TaskStatus::Stopped | TaskStatus::Failed | TaskStatus::Done => false,
            }
    })
}

/// Formats minutes into human-readable span text such as `1h40m`, `2h`, or `45m`.
#[must_use]
pub fn format_span(minutes: u64) -> String {
    let hours = minutes / 60;
    let mins = minutes % 60;
    match (hours, mins) {
        (0, _) => format!("{mins}m"),
        (h, 0) => format!("{h}h"),
        (h, m) => format!("{h}h{m}m"),
    }
}

/// Includes only positive elapsed time when the caller's clock precedes a run start.
#[must_use]
pub fn worked_secs(lead: &Member, now: Timestamp) -> u64 {
    let running = lead.current_run().map_or(0, |run| {
        let seconds = (now.as_utc() - run.started_at().as_utc()).whole_seconds();
        u64::try_from(seconds).unwrap_or(0)
    });
    lead.lead_worked_secs().saturating_add(running)
}

/// A previous round's PR cannot authorize a shift during a newer round without one.
///
/// A run records every open round of its team, so the newest open round of the lead's run may be another
/// member's work. A round whose item is in progress or being fixed by someone other than the lead is skipped:
/// the shift is judged on the lead's own rounds.
fn has_pull_request(lead: &Member, team: &Team) -> bool {
    let is_another_members_work = |round: &crate::state::Round| {
        round.item().and_then(|id| team.item(id)).is_some_and(|item| {
            matches!(
                item.phase(),
                ItemPhase::InProgress { assignee, .. } | ItemPhase::Fixing { assignee, .. }
                    if *assignee != lead.agent().agent_name()
            )
        })
    };
    let from_run = |run: &crate::state::Run| {
        run.rounds()
            .iter()
            .rev()
            .filter_map(|id| team.round(id))
            .find(|round| round.is_open() && !is_another_members_work(round))
    };
    let assigned = || {
        team.rounds()
            .iter()
            .rev()
            .filter(|round| round.is_open())
            .find(|round| {
                round.item().and_then(|id| team.item(id)).is_some_and(|item| {
                    matches!(item.phase(),
                    ItemPhase::InProgress { assignee, .. } | ItemPhase::Fixing { assignee, .. }
                        if *assignee == lead.agent().agent_name())
                })
            })
    };
    let Some(round) = lead
        .current_run()
        .and_then(from_run)
        .or_else(assigned)
        .or_else(|| lead.runs().last().and_then(from_run))
        .or_else(|| {
            let mut open = team.open_rounds();
            let only = open.next()?;
            open.next().is_none().then_some(only)
        })
    else {
        return false;
    };
    round.delivered_by().is_some()
        || round.part_pull_request().is_some()
        || round.item().and_then(|id| team.item(id)).is_some_and(|item| {
            matches!(
                item.phase(),
                ItemPhase::InReview { .. }
                    | ItemPhase::Fixing { .. }
                    | ItemPhase::Approved { .. }
                    | ItemPhase::Done {
                        completion: Completion::Merged { .. }
                    }
            )
        })
}

/// Task trades move holders, so recover each original slot from its earliest holding.
fn team_order(team: &Team) -> Vec<AgentName> {
    let roster = team.crew().roster();
    let current: Vec<_> = roster
        .iter()
        .filter(|(role, _)| *role != Role::Worker)
        .map(|(_, member)| member.agent().agent_name())
        .collect();
    let mut order = Vec::new();
    for (_, member) in roster.iter().filter(|(role, _)| *role != Role::Worker) {
        let original = member
            .past_holders()
            .first()
            .map_or_else(|| member.agent().agent_name(), |holding| holding.agent.agent_name());
        if current.contains(&original) && !order.contains(&original) {
            order.push(original);
        }
    }
    for name in current {
        if !order.contains(&name) {
            order.push(name);
        }
    }
    order
}

#[cfg(test)]
mod tests;
