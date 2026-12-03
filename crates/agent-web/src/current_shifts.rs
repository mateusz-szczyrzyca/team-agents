//! The lead shifts going on and the ones due within ten minutes, listed on the start page.
//!
//! The worked time and the hand-over target are the decisions of the daemon: the same functions give the numbers of
//! `agent status`, and the target of a due shift is the one the daemon picks at its boundary.

use agent_core::config::{AccountName, Config};
use agent_core::decide::shift::{ShiftCheck, ShiftLimits, format_span, shift_target_except, worked_secs};
use agent_core::ids::AgentName;
use agent_core::kinds::Role;
use agent_core::local_time::Zone;
use agent_core::state::{Member, State, Team, Timestamp};
use agent_core::status::TaskStatus;
use agent_runtime::settings::Settings;
use agent_runtime::store::Home;
use time::Duration;

use crate::clock::page_clock;
use crate::closed::is_closed;
use crate::html::{Html, Markup};
use crate::when::shown;

/// Seconds in a minute: the configured limit is in minutes, the clock in seconds.
const SECS_PER_MINUTE: u64 = 60;

/// How long before its limit a shift is listed with its hand-over: the last ten minutes.
const PLANNING_WINDOW_SECS: u64 = 10 * SECS_PER_MINUTE;

/// The section of the start page with the lead shifts, refreshed on `sse:tick` because the worked time moves with the
/// clock and not with the state. Planned hand-over times are written in `zone`.
pub(crate) async fn block(home: &Home, state: &State, zone: Zone) -> Markup {
    let mut html = Html::new();
    html.raw("<section id=\"current-shifts\" hx-get=\"/fragment/current-shifts\" hx-trigger=\"sse:tick\" hx-swap=\"outerHTML\"><h2>Current shifts</h2>");
    match page_clock() {
        None => {
            html.raw("<p>")
                .text("The clock cannot be read, so the shifts are not listed.")
                .raw("</p>");
        }
        Some(now) => match Settings::load(home).await {
            Ok(settings) => body(&mut html, state, &settings.config, now, zone),
            Err(error) => {
                html.raw("<p data-reason>")
                    .text("The configuration cannot be read, so the shifts are not known: ")
                    .text(crate::current_pauses::settings_reason(&error))
                    .raw("</p>");
            }
        },
    }
    html.raw("</section>");
    html.finish()
}

/// The rows of the lead tasks, or the line saying that shifts are off or that no lead is working.
fn body(html: &mut Html, state: &State, config: &Config, now: Timestamp, zone: Zone) {
    let limit = config.limits().lead_shift_minutes;
    if limit == 0 {
        html.raw("<p>")
            .text("Shifts are off (lead_shift_minutes = 0).")
            .raw("</p>");
        return;
    }
    let leads: Vec<(&Team, &Member)> = state
        .teams()
        .iter()
        .filter(|team| !is_closed(team))
        .flat_map(|team| {
            team.crew()
                .roster()
                .into_iter()
                .filter(|(role, lead)| {
                    matches!(role, Role::Solo | Role::Coordinator)
                        && !matches!(
                            lead.status(),
                            TaskStatus::Done | TaskStatus::Stopped | TaskStatus::Failed
                        )
                })
                .map(move |(_, lead)| (team, lead))
        })
        .collect();
    if leads.is_empty() {
        html.raw("<p>").text("No lead is working.").raw("</p>");
        return;
    }
    let unavailable = unavailable_agents(state, config, now);
    let replacement = config.replacement();
    let limits = Limits {
        minutes: limit,
        replacement_agents: replacement.agents(),
        unavailable: &unavailable,
    };
    html.raw("<ul>");
    for (team, lead) in leads {
        render_row(html, zone, state, now, &limits, team, lead);
    }
    html.raw("</ul>");
}

/// What a shift is judged against: the configured limit, the replacements and the agents that take nothing new.
struct Limits<'a> {
    /// The configured worked minutes per holder, above zero here.
    minutes: u32,
    /// The rotation order of the solo tasks' replacements.
    replacement_agents: &'a [AgentName],
    /// The agents whose account is paused or held at the moment of the page.
    unavailable: &'a [AgentName],
}

/// One row: the lead, its team, its task, the worked time and, within the planning window, the hand-over.
fn render_row(
    html: &mut Html,
    zone: Zone,
    state: &State,
    now: Timestamp,
    limits: &Limits<'_>,
    team: &Team,
    lead: &Member,
) {
    let task = lead.task();
    let limit_secs = u64::from(limits.minutes) * SECS_PER_MINUTE;
    let worked = worked_secs(lead, now);
    let plan = planned(state, now, limits, team, lead, limit_secs, worked);
    html.raw("<li data-shift=\"").attr(task.as_str()).raw("\"");
    if plan.is_some() {
        html.raw(" data-planned=\"true\"");
    }
    html.raw("><a href=\"/model/")
        .attr(lead.agent().agent_name().as_str())
        .raw("\">")
        .text(lead.agent().agent_name().as_str())
        .raw("</a> leads <a href=\"/team/")
        .attr(team.id().as_str())
        .raw("\">")
        .text(team.id().as_str())
        .raw("</a> (<a href=\"/task/")
        .attr(task.as_str())
        .raw("\">")
        .text(task.as_str())
        .raw("</a>): ")
        .text(&format!(
            "{} of {} worked",
            format_span(worked / SECS_PER_MINUTE),
            format_span(u64::from(limits.minutes))
        ));
    if let Some(plan) = plan {
        html.text(", ");
        plan.write(html, zone, now);
    }
    html.raw("</li>");
}

/// The hand-over of a shift within its planning window.
struct Plan {
    /// Whether the limit is reached already: the hand-over is due at the next tick, not planned for a moment.
    due: bool,
    /// When the daemon hands the task over: the moment the limit is reached, which is `now` once it is due.
    at: Timestamp,
    /// Who takes the task: an agent, or none is free. Never [`ShiftCheck::NotDue`], which is no plan.
    target: ShiftCheck,
}

impl Plan {
    /// Writes the plan into the row: the hand-over moment and the agent linked to its page, or the note that none is
    /// free.
    fn write(&self, html: &mut Html, zone: Zone, now: Timestamp) {
        let ShiftCheck::To(agent) = &self.target else {
            html.text(if self.due {
                "due now, no free agent"
            } else {
                "planned: no free agent"
            });
            return;
        };
        if self.due {
            html.text("due now, hands over to ");
        } else {
            html.text(&format!(
                "planned: hands over at {} to ",
                shown(zone, self.at, Some(now))
            ));
        }
        html.raw("<a href=\"/model/")
            .attr(agent.as_str())
            .raw("\">")
            .text(agent.as_str())
            .raw("</a>");
    }
}

/// The plan of `lead`'s shift when it is within [`PLANNING_WINDOW_SECS`] of its limit and the daemon would hand it over;
/// `None` otherwise, and also when the hand-over moment is outside the range of the clock, which a real clock never is. The target is chosen at the moment the limit is reached, as the daemon chooses it.
fn planned(
    state: &State,
    now: Timestamp,
    limits: &Limits<'_>,
    team: &Team,
    lead: &Member,
    limit_secs: u64,
    worked: u64,
) -> Option<Plan> {
    if worked.saturating_add(PLANNING_WINDOW_SECS) < limit_secs {
        return None;
    }
    let remaining = limit_secs.saturating_sub(worked);
    let due = worked >= limit_secs;
    let check_at = if due {
        now
    } else {
        let seconds = i64::try_from(remaining).ok()?;
        Timestamp::from_utc(now.as_utc() + Duration::seconds(seconds)).ok()?
    };
    let shift_limits = ShiftLimits {
        lead_shift_minutes: limits.minutes,
        now: check_at,
        replacement_agents: limits.replacement_agents,
    };
    let target = shift_target_except(lead.task(), team, state, &shift_limits, limits.unavailable);
    if target == ShiftCheck::NotDue {
        return None;
    }
    Some(Plan {
        due,
        at: check_at,
        target,
    })
}

/// The agents of the accounts that are paused or held at `now`: they take nothing new.
fn unavailable_agents(state: &State, config: &Config, now: Timestamp) -> Vec<AgentName> {
    let paused = state
        .account_pauses()
        .filter(|(_, pause)| now < pause.until)
        .map(|(name, _)| name.clone());
    let held = config
        .accounts()
        .keys()
        .filter(|name| state.account_hold_until(name).is_some_and(|until| now < until))
        .cloned();
    let accounts: Vec<AccountName> = paused.chain(held).collect();
    config
        .agents()
        .iter()
        .filter(|(_, agent)| agent.account.as_ref().is_some_and(|account| accounts.contains(account)))
        .map(|(name, _)| name.clone())
        .collect()
}

#[cfg(test)]
mod tests;
