//! Bounded proposal wake ranges preserve the pending proposal backlog.
use std::num::NonZeroU32;
use std::time::Duration;

use super::{Limits, Step, Supervision, WakeEvent};

/// Builds a proposal wake with a canonical test identifier and command.
fn proposal(id: u32, command: &str) -> WakeEvent {
    WakeEvent::Proposal {
        id: format!("P-{id}").parse().expect("test proposal id is valid"),
        command: command.to_owned(),
    }
}

/// Builds all individual proposal wakes in the inclusive range.
fn proposals(first: u32, last: u32) -> Vec<WakeEvent> {
    (first..=last).map(|id| proposal(id, "answer")).collect()
}

/// Builds a proposal backlog range with canonical test identifiers.
fn backlog(first: u32, last: u32) -> WakeEvent {
    WakeEvent::ProposalBacklog {
        first: format!("P-{first}").parse().expect("test first proposal id is valid"),
        last: format!("P-{last}").parse().expect("test last proposal id is valid"),
    }
}

/// Returns the supervisor limits used by these tests.
fn limits(runs_per_hour: u32) -> Limits {
    Limits {
        runs_per_hour: NonZeroU32::new(runs_per_hour).expect("test run limit is positive"),
        run_length: Duration::from_secs(1200),
    }
}

#[test]
fn finishing_a_run_delivers_sixteen_proposals_individually() {
    let mut supervision = Supervision::new(limits(6));
    assert_eq!(
        supervision.offer(Duration::ZERO, WakeEvent::Question),
        Step::Start(vec![WakeEvent::Question])
    );

    for event in proposals(1, 16) {
        assert_eq!(supervision.offer(Duration::from_secs(60), event), Step::Wait);
    }

    assert_eq!(
        supervision.finish(Duration::from_secs(120)),
        Step::Start(proposals(1, 16))
    );
}

#[test]
fn finishing_a_run_coalesces_proposals_after_the_first_sixteen_into_a_range() {
    let mut supervision = Supervision::new(limits(6));
    assert_eq!(
        supervision.offer(Duration::ZERO, WakeEvent::Question),
        Step::Start(vec![WakeEvent::Question])
    );

    for event in proposals(1, 40) {
        assert_eq!(supervision.offer(Duration::from_secs(60), event), Step::Wait);
    }

    let mut expected = proposals(1, 16);
    expected.push(backlog(17, 40));
    assert_eq!(supervision.finish(Duration::from_secs(120)), Step::Start(expected));
}

#[test]
fn polling_after_the_hour_delivers_the_bounded_proposal_backlog() {
    let mut supervision = Supervision::new(limits(1));
    assert_eq!(
        supervision.offer(Duration::ZERO, WakeEvent::Question),
        Step::Start(vec![WakeEvent::Question])
    );
    assert_eq!(supervision.finish(Duration::from_secs(60)), Step::Wait);

    let mut limited = Vec::new();
    for event in proposals(1, 100) {
        limited.push(supervision.offer(Duration::from_secs(120), event));
    }
    let mut expected_limited = vec![Step::Limited { notify: false }; 100];
    expected_limited[0] = Step::Limited { notify: true };
    assert_eq!(limited, expected_limited);

    let mut expected = proposals(1, 16);
    expected.push(backlog(17, 100));
    assert_eq!(supervision.poll(Duration::from_secs(3600)), Step::Start(expected));
}

#[test]
fn repeated_proposal_ids_coalesce_even_when_the_command_differs() {
    let mut supervision = Supervision::new(limits(6));
    assert_eq!(
        supervision.offer(Duration::ZERO, WakeEvent::Question),
        Step::Start(vec![WakeEvent::Question])
    );
    assert_eq!(
        supervision.offer(Duration::from_secs(60), proposal(1, "answer")),
        Step::Wait
    );
    assert_eq!(
        supervision.offer(Duration::from_secs(60), proposal(1, "stop")),
        Step::Wait
    );

    assert_eq!(
        supervision.finish(Duration::from_secs(120)),
        Step::Start(vec![proposal(1, "answer")])
    );
}

#[test]
fn backlog_ids_inside_the_range_add_nothing_and_out_of_order_ids_widen_it() {
    let mut supervision = Supervision::new(limits(6));
    assert_eq!(
        supervision.offer(Duration::ZERO, WakeEvent::Question),
        Step::Start(vec![WakeEvent::Question])
    );
    for event in proposals(1, 16) {
        assert_eq!(supervision.offer(Duration::from_secs(60), event), Step::Wait);
    }
    for id in [40, 30, 25, 17, 50] {
        assert_eq!(
            supervision.offer(Duration::from_secs(60), proposal(id, "answer")),
            Step::Wait
        );
    }

    let mut expected = proposals(1, 16);
    expected.push(backlog(17, 50));
    assert_eq!(supervision.finish(Duration::from_secs(120)), Step::Start(expected));
}

#[test]
fn distinct_direct_backlog_offers_merge_to_one_widened_range() {
    let mut supervision = Supervision::new(limits(6));
    assert_eq!(
        supervision.offer(Duration::ZERO, WakeEvent::Question),
        Step::Start(vec![WakeEvent::Question])
    );
    assert_eq!(supervision.offer(Duration::from_secs(60), backlog(20, 30)), Step::Wait);
    assert_eq!(supervision.offer(Duration::from_secs(60), backlog(10, 25)), Step::Wait);
    assert_eq!(supervision.offer(Duration::from_secs(60), backlog(35, 40)), Step::Wait);

    assert_eq!(
        supervision.finish(Duration::from_secs(120)),
        Step::Start(vec![backlog(10, 40)])
    );
}

#[test]
fn proposal_backlog_keeps_the_queue_at_twenty_four_entries_with_unit_events() {
    let mut supervision = Supervision::new(limits(6));
    assert_eq!(
        supervision.offer(Duration::ZERO, WakeEvent::Question),
        Step::Start(vec![WakeEvent::Question])
    );
    for event in proposals(1, 40) {
        assert_eq!(supervision.offer(Duration::from_secs(60), event), Step::Wait);
    }
    for event in [
        WakeEvent::Question,
        WakeEvent::Notice,
        WakeEvent::Merge,
        WakeEvent::Stall,
        WakeEvent::DaemonSilent,
        WakeEvent::Room,
        WakeEvent::Tick,
    ] {
        assert_eq!(supervision.offer(Duration::from_secs(60), event), Step::Wait);
    }

    let mut expected = proposals(1, 16);
    expected.push(backlog(17, 40));
    expected.extend([
        WakeEvent::Question,
        WakeEvent::Notice,
        WakeEvent::Merge,
        WakeEvent::Stall,
        WakeEvent::DaemonSilent,
        WakeEvent::Room,
        WakeEvent::Tick,
    ]);
    assert_eq!(expected.len(), 24);
    assert_eq!(supervision.finish(Duration::from_secs(120)), Step::Start(expected));
}
