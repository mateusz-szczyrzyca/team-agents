//! The pauses that hold runs now, listed on the start page: paused accounts, held accounts and paused tasks of open
//! teams, with what keeps each of them waiting.

use std::cmp::Reverse;

use agent_core::config::{AccountName, Config};
use agent_core::decide::limit::Limit;
use agent_core::ids::AgentName;
use agent_core::local_time::Zone;
use agent_core::state::{AccountPause, Member, Run, State, Team, Timestamp};
use agent_core::status::TaskStatus;
use agent_runtime::settings::Settings;
use agent_runtime::store::Home;

use crate::clock::{machine_zone, page_clock};
use crate::closed::is_closed;
use crate::html::{Html, Markup};
use crate::when::shown;

/// One row of the section, before it is written.
struct Row<'a> {
    /// When the newest run of the row started; `None` when the row has no run to date it by.
    start: Option<Timestamp>,
    /// What the row lists.
    kind: Kind<'a>,
}

/// What a row lists.
enum Kind<'a> {
    /// An account whose pause has not ended.
    Account {
        /// The paused account.
        name: &'a AccountName,
        /// The pause and its reason.
        pause: &'a AccountPause,
    },
    /// An account whose hold has not ended.
    Hold {
        /// The held account.
        name: &'a AccountName,
        /// The end of the hold.
        until: Timestamp,
    },
    /// A paused task of a team that is not closed.
    Task {
        /// The team of the task.
        team: &'a Team,
        /// The paused member, which is the task.
        member: &'a Member,
        /// What keeps the task waiting.
        reason: Reason<'a>,
    },
}

/// What keeps a paused task waiting.
enum Reason<'a> {
    /// Its account is paused until `until`.
    Paused {
        /// The account of the agent.
        account: &'a AccountName,
        /// The end of the pause.
        until: Timestamp,
    },
    /// Its account is held until `until`, and no pause holds it.
    Held {
        /// The account of the agent.
        account: &'a AccountName,
        /// The end of the hold.
        until: Timestamp,
    },
    /// Neither its account nor its agent holds it: the human paused it.
    Human,
    /// The configuration cannot be read, so its account is not known.
    Unknown,
}

/// The section of the start page with the pauses that hold runs now.
/// The clock and the configuration are read here: a clock that cannot be read lists nothing, and a configuration
/// that cannot be read is said on the page, with the rows that do not need it.
pub(crate) async fn block(home: &Home, state: &State) -> Markup {
    let mut html = Html::new();
    html.raw("<section id=\"current-pauses\" hx-get=\"/fragment/current-pauses\" hx-trigger=\"sse:state\" hx-swap=\"outerHTML\"><h2>Current pauses</h2>");
    let Some(now) = page_clock() else {
        html.raw("<p>")
            .text("The clock cannot be read, so the pauses are not listed.")
            .raw("</p></section>");
        return html.finish();
    };
    let (config, config_error) = match Settings::load(home).await {
        Ok(settings) => (Some(settings.config), None),
        Err(error) => (None, Some(error.to_string())),
    };
    if let Some(error) = &config_error {
        html.raw("<p data-reason>")
            .text("The configuration cannot be read, so agents, holds and accounts of tasks are not known: ")
            .text(error)
            .raw("</p>");
    }
    let mut rows = rows(state, config.as_ref(), now);
    rows.sort_by_key(|row| Reverse(row.start));
    if rows.is_empty() {
        html.raw("<p>Nothing is paused.</p>");
    } else {
        let zone = machine_zone();
        html.raw("<ul>");
        for row in &rows {
            render_row(&mut html, zone, now, config.as_ref(), row);
        }
        html.raw("</ul>");
    }
    html.raw("</section>");
    html.finish()
}

/// Every pause and hold that has not ended at `now`, and every paused task of an open team.
/// Holds are found through the accounts of the configuration: the state offers no list of them.
fn rows<'a>(state: &'a State, config: Option<&'a Config>, now: Timestamp) -> Vec<Row<'a>> {
    let mut rows: Vec<Row<'a>> = state
        .account_pauses()
        .filter(|(_, pause)| now < pause.until)
        .map(|(name, pause)| Row {
            start: None,
            kind: Kind::Account { name, pause },
        })
        .collect();
    if let Some(config) = config {
        rows.extend(config.accounts().keys().filter_map(|name| {
            let until = state.account_hold_until(name).filter(|until| now < *until)?;
            Some(Row {
                start: None,
                kind: Kind::Hold { name, until },
            })
        }));
    }
    for team in state.teams().iter().filter(|team| !is_closed(team)) {
        for (_, member) in team.crew().roster() {
            if member.status() != TaskStatus::Paused {
                continue;
            }
            rows.push(Row {
                start: member.runs().last().map(Run::started_at),
                kind: Kind::Task {
                    team,
                    member,
                    reason: reason(state, config, &member.agent().agent_name(), now),
                },
            });
        }
    }
    rows
}

/// What keeps the runs of `agent` waiting at `now`: its account's pause, else its account's hold, else the human.
fn reason<'a>(state: &'a State, config: Option<&'a Config>, agent: &AgentName, now: Timestamp) -> Reason<'a> {
    let Some(config) = config else {
        return Reason::Unknown;
    };
    let Some(account) = account_of(config, agent) else {
        return Reason::Human;
    };
    if let Some(pause) = state.account_pause(account).filter(|pause| now < pause.until) {
        return Reason::Paused {
            account,
            until: pause.until,
        };
    }
    match state.account_hold_until(account).filter(|until| now < *until) {
        Some(until) => Reason::Held { account, until },
        None => Reason::Human,
    }
}

/// The account of `agent` in the configuration: the agents first, then the investigators.
fn account_of<'a>(config: &'a Config, agent: &AgentName) -> Option<&'a AccountName> {
    if let Some(configured) = config.agents().get(agent) {
        return configured.account.as_ref();
    }
    config
        .investigators()
        .iter()
        .find(|(name, _)| AgentName::from(*name) == *agent)
        .and_then(|(_, investigator)| investigator.account.as_ref())
}

/// The agents of the configuration whose account is `account`, in the order of their names.
fn agents_of<'a>(config: &'a Config, account: &AccountName) -> impl Iterator<Item = &'a AgentName> {
    config
        .agents()
        .iter()
        .filter(move |(_, agent)| agent.account.as_ref() == Some(account))
        .map(|(name, _)| name)
}

/// Writes one row: the pause or hold of an account with the agents of the account, or a paused task with its agent,
/// its team and what keeps it waiting.
fn render_row(html: &mut Html, zone: Zone, now: Timestamp, config: Option<&Config>, row: &Row<'_>) {
    match &row.kind {
        Kind::Account { name, pause } => {
            let reason = match pause.reason {
                Limit::Quota { .. } => "quota",
                Limit::RateLimit => "rate limit",
            };
            html.raw("<li data-pause=\"account\" data-name=\"")
                .attr(name.as_str())
                .raw("\">")
                .text(&format!(
                    "account {name} paused until {} ({reason})",
                    shown(zone, pause.until, Some(now))
                ));
            if let Some(config) = config {
                let agents: Vec<&AgentName> = agents_of(config, name).collect();
                if !agents.is_empty() {
                    html.text(", agents ");
                    for (index, agent) in agents.iter().enumerate() {
                        if index > 0 {
                            html.text(", ");
                        }
                        link(html, &format!("/model/{agent}"), agent.as_str());
                    }
                }
            }
            html.raw("</li>");
        }
        Kind::Hold { name, until } => {
            html.raw("<li data-pause=\"hold\" data-name=\"")
                .attr(name.as_str())
                .raw("\">")
                .text(&format!("account {name} held until {}", shown(zone, *until, Some(now))));
            let hold_at = config
                .and_then(|config| config.accounts().get(name))
                .and_then(agent_core::config::Account::hold_at);
            if let Some(hold) = hold_at {
                html.text(&format!(" (hold_at {:.0}%)", hold.share() * 100.0));
            }
            html.raw("</li>");
        }
        Kind::Task { team, member, reason } => {
            let task = member.task().as_str();
            html.raw("<li data-pause=\"task\" data-name=\"").attr(task).raw("\">");
            link(html, &format!("/task/{task}"), task);
            html.text(" (")
                .text(member.agent().agent_name().as_str())
                .text(", team ");
            link(html, &format!("/team/{}", team.id()), team.id().as_str());
            html.text(") ");
            match reason {
                Reason::Paused { account, until } => {
                    html.text(&format!(
                        "paused, account {account} paused until {}",
                        shown(zone, *until, Some(now))
                    ));
                }
                Reason::Held { account, until } => {
                    html.text(&format!(
                        "paused, account {account} held until {}",
                        shown(zone, *until, Some(now))
                    ));
                }
                Reason::Human => {
                    html.text("paused by the human");
                }
                Reason::Unknown => {
                    html.text("paused, its account is not known: the configuration cannot be read");
                }
            }
            html.raw("</li>");
        }
    }
}

/// A link whose text and address are escaped.
fn link(html: &mut Html, url: &str, text: &str) {
    html.raw("<a href=\"").attr(url).raw("\">").text(text).raw("</a>");
}
