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
use agent_runtime::settings::Settings;
use agent_runtime::store::Home;
use time::Duration;

use crate::clock::page_clock;
use crate::closed::status_is_over;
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
    let limit_for = |team: &Team| {
        config
            .repository_config(team.repo())
            .unwrap_or(config)
            .limits()
            .lead_shift_minutes
    };
    let shifts_off = config.limits().lead_shift_minutes == 0
        && config.repo_names().all(|repo| {
            config
                .repository_config(repo)
                .unwrap_or(config)
                .limits()
                .lead_shift_minutes
                == 0
        });
    if shifts_off {
        html.raw("<p>")
            .text("Shifts are off (lead_shift_minutes = 0).")
            .raw("</p>");
        return;
    }
    let working: Vec<(&Team, &Member)> = state
        .teams()
        .iter()
        .flat_map(|team| {
            team.crew()
                .roster()
                .into_iter()
                .filter(|(role, lead)| {
                    // A closed team's leads are all done, stopped or failed: this filter leaves its rows out too.
                    matches!(role, Role::Solo | Role::Coordinator) && !status_is_over(lead.status())
                })
                .map(move |(_, lead)| (team, lead))
                .collect::<Vec<_>>()
        })
        .collect();
    if working.is_empty() {
        html.raw("<p>").text("No lead is working.").raw("</p>");
        return;
    }
    let leads: Vec<(&Team, &Member, u32)> = working
        .into_iter()
        .filter_map(|(team, lead)| {
            let limit = limit_for(team);
            (limit != 0).then_some((team, lead, limit))
        })
        .collect();
    if leads.is_empty() {
        html.raw("<p>")
            .text("Shifts are off (lead_shift_minutes = 0).")
            .raw("</p>");
        return;
    }
    let unavailable = unavailable_agents(state, config, now);
    let replacement = config.replacement();
    html.raw("<ul>");
    for (team, lead, limit) in leads {
        let limits = Limits {
            minutes: limit,
            replacement_agents: replacement.agents(),
            unavailable: &unavailable,
        };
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
    /// When the hand-over comes.
    when: HandOver,
    /// Who takes the task over.
    successor: Successor,
}

/// When the hand-over of a shift within its planning window comes.
enum HandOver {
    /// The limit is reached: the daemon hands the task over at its next check.
    DueNow,
    /// The moment the limit is reached if the lead works on without a break.
    At(Timestamp),
}

/// Who takes a shift over, as the daemon would choose at the limit.
enum Successor {
    /// The next free agent of the rotation.
    Agent(AgentName),
    /// Every other agent of the rotation is busy, or its account is paused or held.
    NoneFree,
    /// The daemon hands nothing over yet: the lead's round has no pull request, or the lead is paused.
    NotChosen,
}

impl Plan {
    /// Writes the plan into the row: the hand-over moment and the agent linked to its page, or why no agent is named.
    fn write(&self, html: &mut Html, zone: Zone, now: Timestamp) {
        match (&self.when, &self.successor) {
            (HandOver::DueNow, Successor::Agent(agent)) => {
                html.text("due now, hands over to ");
                agent_link(html, agent);
            }
            (HandOver::At(at), Successor::Agent(agent)) => {
                html.text(&format!("planned: hands over at {} to ", shown(zone, *at, Some(now))));
                agent_link(html, agent);
            }
            (HandOver::DueNow, Successor::NoneFree) => {
                html.text("due now, no free agent");
            }
            (HandOver::At(_), Successor::NoneFree) => {
                html.text("planned: no free agent");
            }
            (HandOver::DueNow, Successor::NotChosen) => {
                html.text("due now, no agent chosen yet");
            }
            (HandOver::At(at), Successor::NotChosen) => {
                html.text(&format!(
                    "planned: hands over at {}, no agent chosen yet",
                    shown(zone, *at, Some(now))
                ));
            }
        }
    }
}

/// The name of `agent`, linked to its page.
fn agent_link(html: &mut Html, agent: &AgentName) {
    html.raw("<a href=\"/model/")
        .attr(agent.as_str())
        .raw("\">")
        .text(agent.as_str())
        .raw("</a>");
}

/// The plan of `lead`'s shift when its worked time is within [`PLANNING_WINDOW_SECS`] of its limit; `None` otherwise,
/// and also when the hand-over moment is outside the range of the clock, which a real clock never is.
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
    let when = match limit_secs.checked_sub(worked) {
        None | Some(0) => HandOver::DueNow,
        Some(remaining) => {
            let seconds = i64::try_from(remaining).ok()?;
            HandOver::At(Timestamp::from_utc(now.as_utc() + Duration::seconds(seconds)).ok()?)
        }
    };
    let at = match when {
        HandOver::DueNow => now,
        HandOver::At(at) => at,
    };
    Some(Plan {
        when,
        successor: successor(state, at, limits, team, lead),
    })
}

/// The agent the daemon would give `lead`'s task at `at`, the moment its limit is reached.
///
/// The daemon judges a shift on the worked time at the moment it checks. A lead that does not run now gets no nearer
/// its limit by waiting, so the daemon's choice is asked with the limit lowered to the minutes worked at `at`: then
/// only whether the task may be handed over and which agents are free decide. A running lead has worked its whole
/// limit at `at`, so its limit stays as configured.
fn successor(state: &State, at: Timestamp, limits: &Limits<'_>, team: &Team, lead: &Member) -> Successor {
    let worked_minutes = worked_secs(lead, at) / SECS_PER_MINUTE;
    // Worked minutes beyond `u32` are past every limit: the configured one stands.
    let minutes = u32::try_from(worked_minutes).map_or(limits.minutes, |worked| worked.min(limits.minutes));
    let shift_limits = ShiftLimits {
        lead_shift_minutes: minutes,
        now: at,
        replacement_agents: limits.replacement_agents,
    };
    match shift_target_except(lead.task(), team, state, &shift_limits, limits.unavailable) {
        ShiftCheck::To(agent) => Successor::Agent(agent),
        ShiftCheck::NoneFree => Successor::NoneFree,
        ShiftCheck::NotDue => Successor::NotChosen,
    }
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
