//! The accounts whose provider refused a run, as `agent status` shows them until each resumes.

use std::collections::BTreeMap;

use agent_core::config::{AccountName, Config};
use agent_core::decide::account_hold::{Hold, held_accounts, held_until};
use agent_core::decide::account_slot::{AccountSlot, slot_of};
use agent_core::decide::limit::Limit;
use agent_core::decide::slot::runs_going;
use agent_core::ids::AgentName;
use agent_core::ids::TaskId;
use agent_core::limit_reading::LimitWindow;
use agent_core::local_time::Zone;
use agent_core::protocol::TeamSummary;
use agent_core::state::State;
use agent_core::state::{AccountPause, KeptReading, LimitReadings, ReadingOwner, Timestamp};
use agent_core::status::TaskStatus;

#[cfg(test)]
mod tests;

/// A pause further away than this shows its date: a time of day alone would not say which day it is.
const SAME_DAY: time::Duration = time::Duration::hours(24);

/// The lines that name each account paused at `now` with the time its pause ends in the local time `zone` gives and the
/// limit that caused it, in the order of `paused`; `None` when no account is paused.
#[must_use]
pub(crate) fn account_lines<'a>(
    paused: impl Iterator<Item = (&'a AccountName, &'a AccountPause)>,
    now: Timestamp,
    zone: Zone,
) -> Option<String> {
    let lines: Vec<String> = paused
        .filter(|(_, pause)| now < pause.until)
        .map(|(account, pause)| {
            let until = if pause.until.as_utc() - now.as_utc() < SAME_DAY {
                zone.clock_minute(pause.until)
            } else {
                zone.stamp_minute(pause.until)
            };
            let reason = match pause.reason {
                Limit::Quota { .. } => "quota",
                Limit::RateLimit => "rate limit",
            };
            format!("account {account} paused until {until} ({reason})\n")
        })
        .collect();
    (!lines.is_empty()).then(|| lines.concat())
}

/// The lines that tell how much of the rate-limit windows is used at `now`, one per owner, `None` when there is none.
///
/// With `config`: one line per configured account, in name order, whether or not it has a live reading, then one line
/// per agent or investigator without an account that has a live reading; a reading of an owner the configuration does
/// not have is not shown. Without a configuration every live owner is shown. Each line has both windows, `5h` first,
/// and a dash for a window without a live reading.
#[must_use]
pub(crate) fn reading_lines(
    config: Option<&Config>,
    readings: &LimitReadings,
    now: Timestamp,
    zone: Zone,
) -> Option<String> {
    let live = readings.live(now);
    let lines: Vec<String> = match config {
        None => live
            .iter()
            .map(|(owner, kept)| reading_line(owner, kept, now, zone))
            .collect(),
        Some(config) => {
            let accounts = config.accounts().keys().map(|account| {
                let owner = ReadingOwner::Account(account.clone());
                let kept = owner_kept(&live, &owner);
                reading_line(&owner, kept, now, zone)
            });
            let agents = live.iter().filter_map(|(owner, kept)| match owner {
                ReadingOwner::Agent(agent) if is_configured(config, agent) && config.account_of(agent).is_none() => {
                    Some(reading_line(owner, kept, now, zone))
                }
                ReadingOwner::Agent(_) | ReadingOwner::Account(_) => None,
            });
            accounts.chain(agents).collect()
        }
    };
    (!lines.is_empty()).then(|| lines.concat())
}

/// The readings of `owner` in `live`; none when it has no live reading.
fn owner_kept<'a>(live: &'a [(&ReadingOwner, Vec<KeptReading>)], owner: &ReadingOwner) -> &'a [KeptReading] {
    live.iter()
        .find(|(live_owner, _)| *live_owner == owner)
        .map_or(&[], |(_, kept)| kept.as_slice())
}

/// Whether `agent` is an agent or an investigator of `config`.
fn is_configured(config: &Config, agent: &AgentName) -> bool {
    config.agent(agent).is_some()
        || config
            .investigators()
            .keys()
            .any(|investigator| AgentName::from(investigator) == *agent)
}

/// One reading line: the owner, then its `5h` and `7d` windows — `test-claude: 5h 12% (...), 7d —`.
fn reading_line(owner: &ReadingOwner, kept: &[KeptReading], now: Timestamp, zone: Zone) -> String {
    format!(
        "{owner}: {}, {}\n",
        window_cell(kept, LimitWindow::FiveHour, now, zone),
        window_cell(kept, LimitWindow::SevenDay, now, zone)
    )
}

/// The text of `window` in a reading line: its live reading as [`window_text`], or the label and a dash when no live
/// reading has the window.
fn window_cell(kept: &[KeptReading], window: LimitWindow, now: Timestamp, zone: Zone) -> String {
    kept.iter().find(|kept| kept.reading().window() == window).map_or_else(
        || format!("{} —", window_label(window)),
        |kept| window_text(kept, now, zone),
    )
}

/// The label of a limit window in the reading lines.
const fn window_label(window: LimitWindow) -> &'static str {
    match window {
        LimitWindow::FiveHour => "5h",
        LimitWindow::SevenDay => "7d",
    }
}

/// One window of a reading line: `5h 62% (resets 15:30, read 3 min ago)`. The share is rounded to a whole percent.
fn window_text(kept: &KeptReading, now: Timestamp, zone: Zone) -> String {
    let reading = kept.reading();
    let label = window_label(reading.window());
    let resets = reset_text(reading.resets_at(), now, zone);
    let used = reading.used() * 100.0;
    format!(
        "{label} {used:.0}% (resets {resets}, read {})",
        age_text(kept.read_at(), now)
    )
}

/// When `at` comes, in the local time `zone` gives: the time of day within a day of `now`, the date with it further away.
fn reset_text(at: Timestamp, now: Timestamp, zone: Zone) -> String {
    if at.as_utc() - now.as_utc() < SAME_DAY {
        zone.clock_minute(at)
    } else {
        zone.stamp_minute(at)
    }
}

/// How long before `now` a reading was read: `just now` under a minute — and for a clock that went back —, then whole
/// minutes, hours and days.
fn age_text(read_at: Timestamp, now: Timestamp) -> String {
    let age = now.as_utc() - read_at.as_utc();
    if age < time::Duration::MINUTE {
        "just now".to_owned()
    } else if age < time::Duration::HOUR {
        format!("{} min ago", age.whole_minutes())
    } else if age < SAME_DAY {
        format!("{} h ago", age.whole_hours())
    } else {
        format!("{} d ago", age.whole_days())
    }
}

/// What a queued task says of its account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AccountWait {
    /// The account has its `max_runs` going: the note after its status, such as
    /// `waiting for account comp-claude (1/1 runs)`.
    Full(String),
    /// The account is held at its `hold_at`: the text in place of its status, such as
    /// `paused due to second-openai's 5h hold until 18:56`.
    Held(String),
}

/// What each queued task of `teams` whose account is held at `now` says in place of its status, by task, with the reset
/// in the local time `zone` gives.
#[must_use]
pub(crate) fn holds(
    config: &Config,
    state: &State,
    now: Timestamp,
    zone: Zone,
    teams: &[TeamSummary],
) -> BTreeMap<TaskId, String> {
    let held = held_until(state, config, now);
    if held.is_empty() {
        return BTreeMap::new();
    }
    // The window is told when a kept reading holds the account; a hold recorded alone does not say which one it was.
    let windows = held_accounts(state, config, now);
    teams
        .iter()
        .flat_map(|team| &team.members)
        .filter(|member| member.status == TaskStatus::Queued)
        .filter_map(|member| {
            let account = config.account_of(&member.agent.agent_name())?;
            let until = *held.get(account)?;
            let window = match windows.get(account) {
                Some(Hold::Held { window, .. }) => format!(" {}", window_label(*window)),
                Some(Hold::Open) | None => String::new(),
            };
            let said = format!(
                "paused due to {account}'s{window} hold until {}",
                reset_text(until, now, zone)
            );
            Some((member.task.clone(), said))
        })
        .collect()
}

/// What each queued task of `teams` whose account has its `max_runs` going says of it, by task, as the runs of `state`
/// are counted over every team of the daemon, also those that `teams` does not list.
#[must_use]
pub(crate) fn waits(config: &Config, state: &State, teams: &[TeamSummary]) -> BTreeMap<TaskId, String> {
    let going = runs_going(state.teams());
    teams
        .iter()
        .flat_map(|team| &team.members)
        .filter(|member| member.status == TaskStatus::Queued)
        .filter_map(|member| match slot_of(config, &member.agent.agent_name(), &going) {
            AccountSlot::Open => None,
            AccountSlot::Full(full) => Some((member.task.clone(), full.to_string())),
        })
        .collect()
}
