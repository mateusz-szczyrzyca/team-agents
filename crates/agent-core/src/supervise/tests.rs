//! Unit tests of the wake-up rules of a supervisor.

use std::num::NonZeroU32;
use std::time::Duration;

use super::*;

/// Minutes as a [`Duration`], so the tests read as the clock of the loop.
fn minutes(count: u64) -> Duration {
    Duration::from_secs(count * 60)
}

/// Limits of `runs_per_hour` runs an hour, each lasting `run_minutes`.
fn limits(runs_per_hour: u32, run_minutes: u64) -> Limits {
    Limits {
        runs_per_hour: NonZeroU32::new(runs_per_hour).expect("a test limit above zero"),
        run_length: minutes(run_minutes),
    }
}

#[test]
fn a_question_wakes_the_supervisor() {
    let mut supervision = Supervision::new(limits(6, 20));

    let step = supervision.offer(minutes(0), WakeEvent::Question);

    assert_eq!(step, Step::Start(vec![WakeEvent::Question]));
}

#[test]
fn events_during_a_run_go_to_the_next_run() {
    let mut supervision = Supervision::new(limits(6, 20));
    assert_eq!(
        supervision.offer(minutes(0), WakeEvent::Question),
        Step::Start(vec![WakeEvent::Question])
    );

    let during = supervision.offer(minutes(2), WakeEvent::Notice);
    let after = supervision.finish(minutes(3));

    assert_eq!(during, Step::Wait);
    assert_eq!(after, Step::Start(vec![WakeEvent::Notice]));
}

#[test]
fn runs_beyond_the_hourly_limit_wait_and_notify_once() {
    let mut supervision = Supervision::new(limits(2, 20));
    assert_eq!(
        supervision.offer(minutes(0), WakeEvent::Question),
        Step::Start(vec![WakeEvent::Question])
    );
    assert_eq!(supervision.finish(minutes(1)), Step::Wait);
    assert_eq!(
        supervision.offer(minutes(2), WakeEvent::Notice),
        Step::Start(vec![WakeEvent::Notice])
    );
    assert_eq!(supervision.finish(minutes(3)), Step::Wait);

    let first_refusal = supervision.offer(minutes(4), WakeEvent::Merge);
    let second_refusal = supervision.offer(minutes(5), WakeEvent::Tick);
    // The first start, at minute 0, leaves the hour at minute 60: one run is then allowed again.
    let next_hour = supervision.offer(minutes(61), WakeEvent::Stall);

    assert_eq!(first_refusal, Step::Limited { notify: true });
    assert_eq!(second_refusal, Step::Limited { notify: false });
    assert_eq!(
        next_hour,
        Step::Start(vec![WakeEvent::Merge, WakeEvent::Tick, WakeEvent::Stall])
    );
}

#[test]
fn a_run_is_expired_after_run_minutes() {
    let mut supervision = Supervision::new(limits(6, 20));
    assert_eq!(
        supervision.offer(minutes(0), WakeEvent::Question),
        Step::Start(vec![WakeEvent::Question])
    );

    assert!(!supervision.run_expired(minutes(19)));
    assert!(supervision.run_expired(minutes(20)));
}

#[test]
fn a_round_waiting_for_the_harness_is_no_stall() {
    let stall_after = minutes(30);

    assert_eq!(stall(minutes(45), RoundOwner::Harness, stall_after), None);
    assert_eq!(
        stall(minutes(45), RoundOwner::Agent, stall_after),
        Some(WakeEvent::Stall)
    );
    assert_eq!(stall(minutes(30), RoundOwner::Agent, stall_after), None);
}

#[test]
fn a_held_back_queue_starts_on_poll_once_the_hour_has_a_slot() {
    let mut supervision = Supervision::new(limits(1, 20));
    assert_eq!(
        supervision.offer(minutes(0), WakeEvent::Question),
        Step::Start(vec![WakeEvent::Question])
    );
    assert_eq!(supervision.finish(minutes(1)), Step::Wait);
    assert_eq!(
        supervision.offer(minutes(2), WakeEvent::Notice),
        Step::Limited { notify: true }
    );

    // No event comes at minute 60: the loop polls, and the queued notice starts the run.
    let polled = supervision.poll(minutes(60));

    assert_eq!(polled, Step::Start(vec![WakeEvent::Notice]));
}

#[test]
fn a_repeated_wake_event_waits_once_in_the_queue() {
    let mut supervision = Supervision::new(limits(6, 20));
    assert_eq!(
        supervision.offer(minutes(0), WakeEvent::Question),
        Step::Start(vec![WakeEvent::Question])
    );
    assert_eq!(supervision.offer(minutes(2), WakeEvent::Tick), Step::Wait);
    assert_eq!(supervision.offer(minutes(3), WakeEvent::Tick), Step::Wait);

    let after = supervision.finish(minutes(4));

    assert_eq!(after, Step::Start(vec![WakeEvent::Tick]));
}

#[test]
fn the_human_is_notified_again_in_the_next_hour() {
    let mut supervision = Supervision::new(limits(1, 20));
    assert_eq!(
        supervision.offer(minutes(0), WakeEvent::Question),
        Step::Start(vec![WakeEvent::Question])
    );
    assert_eq!(supervision.finish(minutes(1)), Step::Wait);
    assert_eq!(
        supervision.offer(minutes(2), WakeEvent::Notice),
        Step::Limited { notify: true }
    );
    assert_eq!(
        supervision.offer(minutes(3), WakeEvent::Tick),
        Step::Limited { notify: false }
    );
    assert_eq!(
        supervision.poll(minutes(60)),
        Step::Start(vec![WakeEvent::Notice, WakeEvent::Tick])
    );
    assert_eq!(supervision.finish(minutes(61)), Step::Wait);

    let second_hour = supervision.offer(minutes(62), WakeEvent::Question);

    assert_eq!(second_hour, Step::Limited { notify: true });
}

#[test]
fn a_start_exactly_an_hour_old_no_longer_counts() {
    let mut supervision = Supervision::new(limits(1, 20));
    assert_eq!(
        supervision.offer(minutes(0), WakeEvent::Question),
        Step::Start(vec![WakeEvent::Question])
    );
    assert_eq!(supervision.finish(minutes(1)), Step::Wait);

    let at_one_hour = supervision.offer(minutes(60), WakeEvent::Tick);

    assert_eq!(at_one_hour, Step::Start(vec![WakeEvent::Tick]));
}

#[test]
fn a_held_back_queue_reports_when_its_first_run_may_start() {
    let mut supervision = Supervision::new(limits(2, 20));
    assert_eq!(
        supervision.offer(minutes(0), WakeEvent::Question),
        Step::Start(vec![WakeEvent::Question])
    );
    assert_eq!(supervision.finish(minutes(1)), Step::Wait);
    assert_eq!(
        supervision.offer(minutes(10), WakeEvent::Question),
        Step::Start(vec![WakeEvent::Question])
    );
    assert_eq!(supervision.finish(minutes(11)), Step::Wait);
    assert_eq!(
        supervision.offer(minutes(12), WakeEvent::Notice),
        Step::Limited { notify: true }
    );

    // The two starts are at minutes 0 and 10: the first one leaves the hour at minute 60.
    assert_eq!(supervision.next_start(), Some(minutes(60)));
}

#[test]
fn nothing_is_reported_as_next_start_when_no_event_waits() {
    let mut supervision = Supervision::new(limits(1, 20));
    assert_eq!(
        supervision.offer(minutes(0), WakeEvent::Question),
        Step::Start(vec![WakeEvent::Question])
    );

    assert_eq!(supervision.next_start(), None);
}
