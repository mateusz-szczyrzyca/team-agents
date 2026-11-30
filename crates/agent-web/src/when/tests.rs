//! The time of a dashboard line, in a fixed zone so that the tests do not depend on the machine.

use agent_core::local_time::Zone;
use agent_core::state::Timestamp;
use time::UtcOffset;

use super::shown;

/// The moment written in RFC 3339, read as the daemon reads it.
fn moment(text: &str) -> Timestamp {
    text.parse().expect("test moment is RFC 3339")
}

/// The fixed zone of the tests: UTC.
fn utc() -> Zone {
    Zone::Fixed(UtcOffset::UTC)
}

#[test]
fn a_moment_of_the_same_local_day_as_now_shows_the_clock_only() {
    let text = shown(
        utc(),
        moment("2026-11-30T09:15:07Z"),
        Some(moment("2026-11-30T20:00:00Z")),
    );
    assert_eq!(text, "09:15:07");
}

#[test]
fn a_moment_of_another_day_shows_the_full_date_and_time() {
    let text = shown(
        utc(),
        moment("2026-11-29T23:59:59Z"),
        Some(moment("2026-11-30T00:00:01Z")),
    );
    assert_eq!(text, "2026-11-29 23:59:59");
}

#[test]
fn midnight_of_today_shows_the_clock_and_midnight_of_the_next_day_shows_the_date() {
    let today = shown(
        utc(),
        moment("2026-11-30T00:00:00Z"),
        Some(moment("2026-11-30T00:00:01Z")),
    );
    assert_eq!(today, "00:00:00");
    let next = shown(
        utc(),
        moment("2026-12-01T00:00:00Z"),
        Some(moment("2026-11-30T23:59:59Z")),
    );
    assert_eq!(next, "2026-12-01 00:00:00");
}

#[test]
fn the_day_is_the_local_day_of_the_zone() {
    let plus_two = Zone::Fixed(UtcOffset::from_hms(2, 0, 0).expect("valid offset"));
    // 23:30 UTC on the 30th is 01:30 on the 1st in the zone; noon UTC on the 30th is 14:00 on the 30th.
    let text = shown(
        plus_two,
        moment("2026-11-30T23:30:00Z"),
        Some(moment("2026-11-30T12:00:00Z")),
    );
    assert_eq!(text, "2026-12-01 01:30:00");
}

#[test]
fn without_a_clock_every_moment_shows_the_full_form() {
    let text = shown(utc(), moment("2026-11-30T09:15:07Z"), None);
    assert_eq!(text, "2026-11-30 09:15:07");
}
