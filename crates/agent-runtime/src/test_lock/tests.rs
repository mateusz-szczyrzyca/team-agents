use std::time::{Duration, Instant, SystemTime};

use super::{Expired, TimeoutTracker, WaitMark};

#[test]
fn time_spent_waiting_in_line_does_not_count_towards_the_timeout() {
    let start = Instant::now();
    let wall = SystemTime::UNIX_EPOCH;
    let mut tracker = TimeoutTracker::new(start, Duration::from_secs(2), Duration::from_secs(60));

    let waiting = tracker.advance(start + Duration::from_secs(1), wall, WaitMark::Waiting);
    assert_eq!(waiting, None);

    let held = tracker.advance(
        start + Duration::from_secs(2),
        wall,
        WaitMark::Held { changed_at: None },
    );
    assert_eq!(held, None, "one second of active time is under the two-second timeout");

    let expired = tracker.advance(start + Duration::from_secs(3), wall, WaitMark::Inactive);
    assert_eq!(
        expired,
        Some(Expired::Timeout),
        "two seconds of active time reach the timeout"
    );
}

#[test]
fn one_wait_in_line_longer_than_the_limit_expires_as_a_lock_wait() {
    let start = Instant::now();
    let wall = SystemTime::UNIX_EPOCH;
    let mut tracker = TimeoutTracker::new(start, Duration::from_secs(600), Duration::from_secs(1));

    assert_eq!(
        tracker.advance(start + Duration::from_secs(1), wall, WaitMark::Waiting),
        None
    );
    assert_eq!(
        tracker.advance(start + Duration::from_secs(3), wall, WaitMark::Waiting),
        Some(Expired::LockWait {
            waited: Duration::from_secs(3)
        })
    );
}
