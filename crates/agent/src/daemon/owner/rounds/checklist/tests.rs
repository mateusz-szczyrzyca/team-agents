//! Unit tests for the checklist wait calculation.

use super::waited_minutes;
use agent_core::state::Timestamp;

/// Parses a fixed RFC 3339 timestamp for the test.
fn ts(raw: &str) -> Timestamp {
    raw.parse().expect("valid test timestamp")
}

#[test]
fn backwards_clock_counts_as_zero_minutes_waited() {
    let asked = ts("2026-12-17T05:10:00Z");
    let earlier = ts("2026-12-17T05:05:00Z");

    assert_eq!(waited_minutes(earlier, asked), 0);
}

#[test]
fn forward_clock_counts_whole_elapsed_minutes() {
    let asked = ts("2026-12-17T05:00:00Z");
    let later = ts("2026-12-17T05:14:59Z");

    assert_eq!(waited_minutes(later, asked), 14);
}
