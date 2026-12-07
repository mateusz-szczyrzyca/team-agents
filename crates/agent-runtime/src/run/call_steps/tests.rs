//! The pairing of the end of a call with the step recorded for the call.

use std::num::NonZeroU32;

use agent_core::cli::{ActivityEvent, CallEnd, CallOutcome, CallResult, EmittedCall};

use super::CallSteps;

/// A result that went well, with the exit code 0.
fn well() -> CallResult {
    CallResult {
        outcome: CallOutcome::Ok,
        exit_code: Some(0),
        duration: None,
        failure: None,
    }
}

/// The end of the call at `position` among the parser's steps.
fn end(position: u64) -> CallEnd {
    CallEnd {
        call: EmittedCall(position),
        result: well(),
    }
}

/// A step number.
fn number(n: u32) -> NonZeroU32 {
    NonZeroU32::new(n).expect("a literal step number is not zero")
}

/// The command `text`.
fn command(text: &str) -> ActivityEvent {
    ActivityEvent::Command(text.to_owned())
}

#[test]
fn the_end_of_a_call_is_the_result_of_the_step_recorded_for_it_with_the_call_as_label() {
    let mut calls = CallSteps::default();
    calls.returned(&ActivityEvent::Text("I run it.".to_owned()), Some(number(4)));
    calls.returned(&command("cargo test"), Some(number(5)));

    assert_eq!(
        calls.ended(&end(1)),
        Some(ActivityEvent::Ended {
            call: number(5),
            label: "command: cargo test".to_owned(),
            result: well(),
        })
    );
}

#[test]
fn two_calls_open_at_once_are_each_paired_with_their_own_step() {
    let mut calls = CallSteps::default();
    calls.returned(&command("first"), Some(number(1)));
    calls.returned(&command("second"), Some(number(2)));

    let second = calls.ended(&end(1));
    let first = calls.ended(&end(0));

    assert!(matches!(second, Some(ActivityEvent::Ended { call, .. }) if call == number(2)));
    assert!(matches!(first, Some(ActivityEvent::Ended { call, .. }) if call == number(1)));
}

#[test]
fn an_end_of_a_step_that_is_not_a_call_or_was_lost_or_is_unknown_is_not_told() {
    let mut calls = CallSteps::default();
    calls.returned(&ActivityEvent::Text("hello".to_owned()), Some(number(1)));
    calls.returned(&command("lost"), None);

    assert_eq!(calls.ended(&end(0)), None);
    assert_eq!(calls.ended(&end(1)), None);
    assert_eq!(calls.ended(&end(7)), None);
}

#[test]
fn a_long_call_is_labelled_whole_so_that_the_history_masks_it_and_the_log_cuts_it_and_a_call_ends_once() {
    let mut calls = CallSteps::default();
    calls.returned(&command(&"x".repeat(500)), Some(number(1)));

    let told = calls.ended(&end(0));

    assert_eq!(
        told,
        Some(ActivityEvent::Ended {
            call: number(1),
            label: format!("command: {}", "x".repeat(500)),
            result: well(),
        })
    );
    assert_eq!(calls.ended(&end(0)), None);
}

#[test]
fn the_oldest_calls_are_forgotten_when_a_stream_never_closes_them() {
    let mut calls = CallSteps::default();
    for n in 1..=5000_u32 {
        calls.returned(&command("c"), Some(number(n)));
    }

    assert_eq!(calls.ended(&end(0)), None);
    assert!(matches!(calls.ended(&end(4999)), Some(ActivityEvent::Ended { call, .. }) if call == number(5000)));
}
