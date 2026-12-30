//! Boundary and exemption contracts for idle removal.

use super::*;

#[test]
fn idle_decision_table_covers_the_boundary_and_every_exemption() {
    let last: Timestamp = "2026-11-23T00:00:00Z".parse().unwrap();
    for (clock, minutes, hold, expected) in [
        ("2026-11-23T01:59:59Z", 120, Hold::None, Decision::Keep),
        ("2026-11-23T02:00:00Z", 120, Hold::None, Decision::Remove),
        ("2026-11-23T02:00:01Z", 120, Hold::None, Decision::Remove),
        ("2026-11-24T00:00:00Z", 0, Hold::None, Decision::Keep),
        ("2026-11-23T03:00:00Z", 120, Hold::Running, Decision::Keep),
        ("2026-11-23T03:00:00Z", 120, Hold::Human, Decision::Keep),
        ("2026-11-23T03:00:00Z", 120, Hold::Provider, Decision::Keep),
        ("2026-11-23T03:00:00Z", 120, Hold::ExternalMerge, Decision::Keep),
        ("2026-11-22T23:59:59Z", 120, Hold::None, Decision::Keep),
    ] {
        assert_eq!(
            decide(clock.parse().unwrap(), last, Duration::from_secs(minutes * 60), hold),
            expected,
            "{clock}: {hold:?}"
        );
    }
}

#[test]
fn a_new_commit_moves_the_idle_boundary_forward() {
    let now = "2026-11-23T03:00:00Z".parse().unwrap();
    let limit = Duration::from_secs(7200);
    assert_eq!(
        decide(now, "2026-11-23T00:00:00Z".parse().unwrap(), limit, Hold::None),
        Decision::Remove
    );
    assert_eq!(
        decide(now, "2026-11-23T02:30:00Z".parse().unwrap(), limit, Hold::None),
        Decision::Keep
    );
}

#[test]
fn a_finished_team_is_due_at_once_when_disk_is_low() {
    let now: Timestamp = "2026-11-23T03:00:00Z".parse().unwrap();
    let last: Timestamp = "2026-11-23T02:59:59Z".parse().unwrap();
    let low = DiskReclaim {
        low: true,
        reclaim: true,
    };
    assert_eq!(
        decide_reclaim(
            now,
            last,
            Duration::from_secs(7200),
            Hold::None,
            TeamState::Finished,
            low
        ),
        Decision::Remove,
        "a finished team without a hold is due at once below the low limit"
    );
    assert_eq!(
        decide_reclaim(now, last, Duration::ZERO, Hold::None, TeamState::Finished, low),
        Decision::Remove,
        "zero idle_team_minutes still removes a finished team below the low limit"
    );
    assert_eq!(
        decide_reclaim(
            now,
            last,
            Duration::from_secs(7200),
            Hold::None,
            TeamState::Unfinished,
            low
        ),
        Decision::Keep,
        "an unfinished team is not due below the low limit"
    );
}

#[test]
fn low_disk_does_not_override_a_hold() {
    let now: Timestamp = "2026-11-23T03:00:00Z".parse().unwrap();
    let last: Timestamp = "2026-11-23T02:59:59Z".parse().unwrap();
    let low = DiskReclaim {
        low: true,
        reclaim: true,
    };
    for hold in [
        Hold::Running,
        Hold::Queued,
        Hold::Human,
        Hold::Provider,
        Hold::ExternalMerge,
    ] {
        assert_eq!(
            decide_reclaim(now, last, Duration::ZERO, hold, TeamState::Finished, low),
            Decision::Keep,
            "{hold:?}"
        );
    }
}

#[test]
fn low_disk_with_reclaim_off_decides_as_before() {
    let last: Timestamp = "2026-11-23T00:00:00Z".parse().unwrap();
    let now: Timestamp = "2026-11-23T01:59:59Z".parse().unwrap();
    let disk_off = DiskReclaim {
        low: true,
        reclaim: false,
    };
    assert_eq!(
        decide_reclaim(
            now,
            last,
            Duration::from_secs(7200),
            Hold::None,
            TeamState::Finished,
            disk_off
        ),
        Decision::Keep,
        "before the idle limit the team is kept"
    );
    assert_eq!(
        decide_reclaim(now, last, Duration::ZERO, Hold::None, TeamState::Finished, disk_off),
        Decision::Keep,
        "a zero idle limit disables removal as before"
    );
    assert_eq!(
        decide_reclaim(
            "2026-11-23T02:00:00Z".parse().unwrap(),
            last,
            Duration::from_secs(7200),
            Hold::None,
            TeamState::Finished,
            disk_off
        ),
        Decision::Remove,
        "at the idle limit the team is due as before"
    );
}

#[test]
fn low_disk_at_or_above_the_limit_decides_as_before() {
    let last: Timestamp = "2026-11-23T00:00:00Z".parse().unwrap();
    let before_limit: Timestamp = "2026-11-23T01:59:59Z".parse().unwrap();
    let at_limit: Timestamp = "2026-11-23T02:00:00Z".parse().unwrap();
    let not_low = DiskReclaim {
        low: false,
        reclaim: true,
    };
    assert!(
        !not_low.active(),
        "reclaim on with free space at or above the limit is not active"
    );
    assert_eq!(
        decide_reclaim(
            before_limit,
            last,
            Duration::from_secs(7200),
            Hold::None,
            TeamState::Finished,
            not_low
        ),
        Decision::Keep,
        "with free space at or above the limit the idle interval still holds"
    );
    assert_eq!(
        decide_reclaim(
            before_limit,
            last,
            Duration::ZERO,
            Hold::None,
            TeamState::Finished,
            not_low
        ),
        Decision::Keep,
        "with free space at or above the limit a zero idle limit still disables removal"
    );
    assert_eq!(
        decide_reclaim(
            at_limit,
            last,
            Duration::from_secs(7200),
            Hold::None,
            TeamState::Finished,
            not_low
        ),
        Decision::Remove,
        "at the idle limit the team is due as before"
    );
}
