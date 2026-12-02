//! The limits line of an account, from the readings the state keeps.

use agent_core::kinds::CliKind;
use agent_core::limit_reading::{LimitReading, LimitWindow};
use agent_core::local_time::Zone;
use agent_core::state::{KeptReading, LimitReadings, ReadingOwner, Timestamp};

use super::{limits_line, model_limits_line};

fn at(text: &str) -> Timestamp {
    text.parse().unwrap()
}

/// The live readings of an account read at `read_at`, as the state keeps them.
fn kept(windows: &[(LimitWindow, f64, &str)], read_at: &str, now: &str) -> Vec<KeptReading> {
    let owner = ReadingOwner::Account("work".parse().unwrap());
    let readings: Vec<LimitReading> = windows
        .iter()
        .map(|(window, used, resets)| LimitReading::new(*window, *used, at(resets)).unwrap())
        .collect();
    let mut store = LimitReadings::default();
    store.keep(&owner, &readings, at(read_at), at(now));
    store.live(at(now)).into_iter().flat_map(|(_, kept)| kept).collect()
}

#[test]
fn the_limits_line_shows_both_windows_five_hour_first() {
    let now = "2026-11-30T12:00:00Z";
    let readings = kept(
        &[
            (LimitWindow::SevenDay, 0.1, "2026-12-03T00:00:00Z"),
            (LimitWindow::FiveHour, 0.62, "2026-11-30T15:30:00Z"),
        ],
        "2026-11-30T11:57:00Z",
        now,
    );

    assert_eq!(
        limits_line(&readings, at(now), Zone::Utc),
        "5h 62% (resets 2026-11-30T15:30:00Z, read 3 min ago), 7d 10% (resets 2026-12-03T00:00:00Z, read 3 min ago)"
    );
}

#[test]
fn the_limits_line_has_a_dash_for_a_window_without_a_live_reading() {
    let now = "2026-11-30T12:00:00Z";
    let readings = kept(
        &[(LimitWindow::FiveHour, 0.5, "2026-11-30T15:30:00Z")],
        "2026-11-30T12:00:00Z",
        now,
    );

    assert_eq!(
        limits_line(&readings, at(now), Zone::Utc),
        "5h 50% (resets 2026-11-30T15:30:00Z, read just now), 7d —"
    );
}

#[test]
fn the_limits_line_is_two_dashes_when_nothing_is_kept() {
    assert_eq!(limits_line(&[], at("2026-11-30T12:00:00Z"), Zone::Utc), "5h —, 7d —");
}

#[test]
fn an_opencode_model_without_readings_says_pay_per_use() {
    assert_eq!(
        model_limits_line(&[], at("2026-11-30T12:00:00Z"), Zone::Utc, CliKind::Opencode),
        "pay per use, no 5h/7d windows"
    );
}

#[test]
fn an_opencode_model_with_readings_still_shows_the_readings() {
    let now = "2026-11-30T12:00:00Z";
    let readings = kept(
        &[(LimitWindow::FiveHour, 0.62, "2026-11-30T15:30:00Z")],
        "2026-11-30T11:57:00Z",
        now,
    );
    assert_eq!(
        model_limits_line(&readings, at(now), Zone::Utc, CliKind::Opencode),
        "5h 62% (resets 2026-11-30T15:30:00Z, read 3 min ago), 7d —"
    );
}

#[test]
fn a_claude_model_without_readings_still_shows_the_windows() {
    assert_eq!(
        model_limits_line(&[], at("2026-11-30T12:00:00Z"), Zone::Utc, CliKind::Claude),
        "5h —, 7d —"
    );
}
