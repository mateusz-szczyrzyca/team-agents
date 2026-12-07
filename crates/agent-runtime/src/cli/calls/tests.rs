use agent_core::cli::{CallOutcome, EmittedCall};

use super::*;

/// The result of a call that went well and told nothing else.
fn well() -> CallResult {
    result_of(None)
}

#[test]
fn first_line_is_the_first_line_with_something_in_it_trimmed() {
    let cases = [
        ("one\ntwo", Some("one")),
        ("\n  \n  padded  \nnext", Some("padded")),
        ("", None),
        (" \n\t\n", None),
        ("naïve — ünïcode\nx", Some("naïve — ünïcode")),
    ];

    for (text, expected) in cases {
        assert_eq!(first_line(text).as_deref(), expected, "{text:?}");
    }
}

#[test]
fn result_of_an_error_is_failed_with_its_first_line_and_of_none_is_ok() {
    assert_eq!(
        (
            result_of(Some("bad\nworse")).outcome,
            result_of(Some("bad\nworse")).failure
        ),
        (CallOutcome::Failed, Some("bad".to_owned()))
    );
    assert_eq!((well().outcome, well().failure), (CallOutcome::Ok, None));
}

#[test]
fn a_call_is_paired_by_its_id_and_its_position_counts_the_lines_before() {
    let mut calls = Calls::default();
    calls.open(Some("a"), 1);
    calls.line_read(3);
    calls.open(Some("b"), 0);
    calls.line_read(1);

    calls.close(Some("b"), well());
    calls.close(Some("a"), well());

    let ends: Vec<EmittedCall> = calls.take().into_iter().map(|end| end.call).collect();
    assert_eq!(ends, vec![EmittedCall(3), EmittedCall(1)]);
    assert_eq!(calls.take(), Vec::new());
}

#[test]
fn a_call_ends_once_and_a_call_without_an_id_or_unknown_never() {
    let mut calls = Calls::default();
    calls.open(Some("a"), 0);
    calls.open(None, 1);

    calls.close(Some("a"), well());
    calls.close(Some("a"), well());
    calls.close(Some("zz"), well());
    calls.close(None, well());

    assert_eq!(calls.take().len(), 1);
}

#[test]
fn a_step_that_ends_in_its_own_line_is_told_at_its_position() {
    let mut calls = Calls::default();
    calls.line_read(2);

    calls.end_here(1, well());

    assert_eq!(calls.take().first().map(|end| end.call), Some(EmittedCall(3)));
}

#[test]
fn the_oldest_open_call_is_forgotten_past_the_bound() {
    let mut calls = Calls::default();
    for number in 0..=MAX_OPEN_CALLS {
        calls.open(Some(&number.to_string()), number);
    }

    calls.close(Some("0"), well());
    calls.close(Some("1"), well());

    let told: Vec<EmittedCall> = calls.take().into_iter().map(|end| end.call).collect();
    assert_eq!(told, vec![EmittedCall(1)]);
}

#[test]
fn a_call_that_ended_is_told_apart_from_one_never_shown_when_its_end_comes_again() {
    let mut calls = Calls::default();
    calls.open(Some("a"), 0);

    let first = calls.close(Some("a"), well());
    let again = calls.close(Some("a"), well());
    let never = calls.close(Some("b"), well());
    let without_id = calls.close(None, well());

    assert_eq!(
        (first, again, never, without_id),
        (
            Closed::Paired,
            Closed::Repeated,
            Closed::NeverOpened,
            Closed::NeverOpened
        )
    );
    assert_eq!(calls.take().len(), 1);
}

#[test]
fn the_ids_of_ended_calls_are_remembered_up_to_a_bound_and_the_oldest_forgotten_first() {
    let mut calls = Calls::default();
    for number in 0..=MAX_CLOSED_CALLS {
        calls.remember_closed(&format!("call-{number}"));
    }

    assert_eq!(
        (
            calls.was_closed("call-0"),
            calls.was_closed("call-1"),
            calls.was_closed(&format!("call-{MAX_CLOSED_CALLS}"))
        ),
        (false, true, true)
    );
}

#[test]
fn an_end_of_a_call_never_shown_is_a_repeat_only_with_the_same_id_call_and_result() {
    let mut calls = Calls::default();
    let ok = result_of(None);
    let failed = result_of(Some("denied"));
    let test = ActivityEvent::Command("cargo test".to_owned());
    let build = ActivityEvent::Command("cargo build".to_owned());

    let first = calls.tell_unseen_once(Some("t"), &test, &ok);
    let same_again = calls.tell_unseen_once(Some("t"), &test, &ok);
    let other_result = calls.tell_unseen_once(Some("t"), &test, &failed);
    let other_call = calls.tell_unseen_once(Some("t"), &build, &ok);
    let first_after_others = calls.tell_unseen_once(Some("t"), &test, &ok);
    let without_id = calls.tell_unseen_once(None, &test, &ok);
    let never_shown = calls.close(Some("t"), ok);

    assert_eq!(
        (
            first,
            same_again,
            other_result,
            other_call,
            first_after_others,
            without_id,
            never_shown
        ),
        (
            Closed::NeverOpened,
            Closed::Repeated,
            Closed::NeverOpened,
            Closed::NeverOpened,
            Closed::Repeated,
            Closed::NeverOpened,
            Closed::NeverOpened
        )
    );
}

#[test]
fn the_ends_told_for_calls_never_shown_are_remembered_up_to_a_bound_and_the_oldest_forgotten_first() {
    let mut calls = Calls::default();
    let call = ActivityEvent::Command("cargo test".to_owned());
    let ok = result_of(None);
    for number in 0..=MAX_CLOSED_CALLS {
        calls.tell_unseen_once(Some(&format!("call-{number}")), &call, &ok);
    }

    let oldest = calls.tell_unseen_once(Some("call-0"), &call, &ok);
    let newest = calls.tell_unseen_once(Some(&format!("call-{MAX_CLOSED_CALLS}")), &call, &ok);

    assert_eq!((oldest, newest), (Closed::NeverOpened, Closed::Repeated));
}
