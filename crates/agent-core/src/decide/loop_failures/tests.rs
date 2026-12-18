use std::num::NonZeroU32;

use super::*;
use crate::cli::{ActivityEvent, CallOutcome, CallResult};

/// An end of a call labeled `label` with the outcome `outcome`.
fn ended(label: &str, outcome: CallOutcome) -> ActivityEvent {
    ActivityEvent::Ended {
        call: NonZeroU32::new(1).unwrap(),
        label: label.to_owned(),
        result: CallResult {
            outcome,
            exit_code: None,
            duration: None,
            failure: None,
        },
    }
}

/// A due answer naming `label` after `failures` failed ends in a row.
fn due(label: &str, failures: u32) -> Due {
    Due {
        label: label.to_owned(),
        failures,
    }
}

#[test]
fn the_same_failing_call_is_due_at_the_limit() {
    let mut counter = LoopFailures::new(3);
    let fail = ended("file edit: README.long.md", CallOutcome::Failed);

    counter.feed(&fail);
    assert_eq!(counter.due(), None);
    counter.feed(&fail);
    assert_eq!(counter.due(), None);
    counter.feed(&fail);
    assert_eq!(counter.due(), Some(due("file edit: README.long.md", 3)));
    counter.feed(&fail);
    assert_eq!(counter.due(), Some(due("file edit: README.long.md", 4)));
}

#[test]
fn an_ok_end_resets_the_count() {
    let mut counter = LoopFailures::new(2);
    let failed = ended("command: false", CallOutcome::Failed);
    let ok = ended("command: false", CallOutcome::Ok);

    counter.feed(&failed);
    counter.feed(&ok);
    counter.feed(&failed);
    assert_eq!(counter.due(), None);
    counter.feed(&failed);
    assert_eq!(counter.due(), Some(due("command: false", 2)));
}

#[test]
fn another_failing_label_starts_again_at_one() {
    let mut counter = LoopFailures::new(3);
    let first = ended("file edit: a.rs", CallOutcome::Failed);
    let other = ended("file edit: b.rs", CallOutcome::Failed);

    counter.feed(&first);
    counter.feed(&first);
    counter.feed(&other);
    assert_eq!(counter.due(), None);
    counter.feed(&other);
    assert_eq!(counter.due(), None);
    counter.feed(&other);
    assert_eq!(counter.due(), Some(due("file edit: b.rs", 3)));
}

#[test]
fn events_that_are_not_call_ends_change_nothing() {
    let mut counter = LoopFailures::new(2);
    let fail = ended("command: false", CallOutcome::Failed);

    counter.feed(&fail);
    for event in [
        ActivityEvent::Text("still working".to_owned()),
        ActivityEvent::Command("false".to_owned()),
        ActivityEvent::FileEdit {
            path: "a.rs".to_owned(),
        },
        ActivityEvent::Error("an error".to_owned()),
        ActivityEvent::Info("an info".to_owned()),
    ] {
        counter.feed(&event);
        assert_eq!(counter.due(), None);
    }
    counter.feed(&fail);
    assert_eq!(counter.due(), Some(due("command: false", 2)));
}

#[test]
fn a_limit_of_zero_is_never_due() {
    let mut counter = LoopFailures::new(0);
    let fail = ended("tool call: Bash echo hi", CallOutcome::Failed);

    for _ in 0..5 {
        counter.feed(&fail);
        assert_eq!(counter.due(), None);
    }
}
