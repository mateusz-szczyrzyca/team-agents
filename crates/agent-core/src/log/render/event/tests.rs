use std::time::Duration;

use super::*;
use crate::cli::{CallOutcome, CallResult};
use crate::protocol::{Client, ControlAction};

/// The text of `event`, by default.
fn brief(event: &ActivityEvent) -> String {
    event_text(event, Detail::Brief)
}

/// A command step.
fn command(text: &str) -> ActivityEvent {
    ActivityEvent::Command(text.to_owned())
}

/// The end of the call at step 3, labelled `label`.
fn ended(label: &str, result: CallResult) -> ActivityEvent {
    ActivityEvent::Ended {
        call: std::num::NonZeroU32::MIN.saturating_add(2),
        label: label.to_owned(),
        result,
    }
}

/// A result that went well.
fn well(exit_code: Option<i64>, duration: Option<Duration>) -> CallResult {
    CallResult {
        outcome: CallOutcome::Ok,
        exit_code,
        duration,
        failure: None,
    }
}

/// A result that failed.
fn badly(exit_code: Option<i64>, duration: Option<Duration>, failure: Option<&str>) -> CallResult {
    CallResult {
        outcome: CallOutcome::Failed,
        exit_code,
        duration,
        failure: failure.map(str::to_owned),
    }
}

#[test]
fn a_step_is_its_kind_and_its_text() {
    let cases = [
        (command("ls -la"), "command: ls -la"),
        (ActivityEvent::Text("Hello".to_owned()), "Hello"),
        (
            ActivityEvent::FileEdit {
                path: "/w/a.rs".to_owned(),
            },
            "file edit: /w/a.rs",
        ),
        (
            ActivityEvent::BusCall {
                tool: "board".to_owned(),
                arguments: "{}".to_owned(),
            },
            "bus call: board {}",
        ),
        (
            ActivityEvent::ToolCall {
                name: "Read".to_owned(),
                summary: "/w/a.rs".to_owned(),
            },
            "tool call: Read /w/a.rs",
        ),
        (ActivityEvent::Error("boom".to_owned()), "error: boom"),
        (
            ActivityEvent::Info("session started s1".to_owned()),
            "info: session started s1",
        ),
        (
            ActivityEvent::Control {
                action: ControlAction::Pause,
                by: Client::Cli,
            },
            "control: pause from the terminal",
        ),
    ];

    for (event, text) in cases {
        assert_eq!(brief(&event), text);
    }
}

#[test]
fn a_command_is_one_line_with_its_newlines_shown_as_escapes() {
    assert_eq!(brief(&command("echo a\necho b\r\n")), r"command: echo a\necho b\r\n");
}

#[test]
fn a_command_is_whole_up_to_the_limit_and_cut_above_it_with_the_number_left_out() {
    let at_limit = "x".repeat(LINE_LIMIT);
    let above = "x".repeat(LINE_LIMIT + 1000);

    assert_eq!(brief(&command(&at_limit)), format!("command: {at_limit}"));
    assert_eq!(
        brief(&command(&above)),
        format!("command: {}… (1000 characters left out)", "x".repeat(LINE_LIMIT))
    );
}

#[test]
fn the_cut_counts_characters_not_bytes() {
    let above = "é".repeat(LINE_LIMIT + 3);

    assert_eq!(
        brief(&command(&above)),
        format!("command: {}… (3 characters left out)", "é".repeat(LINE_LIMIT))
    );
}

#[test]
fn full_detail_cuts_nothing() {
    let long = "x".repeat(3000);

    assert_eq!(event_text(&command(&long), Detail::Full), format!("command: {long}"));
    assert_eq!(
        event_text(&ActivityEvent::Error(long.clone()), Detail::Full),
        format!("error: {long}")
    );
}

#[test]
fn a_message_is_its_first_line_cut_at_120_characters_unless_the_detail_is_full() {
    let message = ActivityEvent::Text(format!("{}\nsecond line", "m".repeat(130)));

    assert_eq!(brief(&message), format!("{}…", "m".repeat(120)));
    assert_eq!(
        event_text(&ActivityEvent::Text("one\ntwo".to_owned()), Detail::Brief),
        "one…"
    );
    assert_eq!(
        event_text(&ActivityEvent::Text("one\ntwo".to_owned()), Detail::Full),
        "one\ntwo"
    );
}

#[test]
fn a_result_tells_the_exit_code_of_a_command_also_zero_and_how_long_it_took() {
    let call = "command: cargo test";
    let cases = [
        (well(Some(0), None), "result: exit 0 — #3 command: cargo test"),
        (
            well(Some(0), Some(Duration::from_millis(3200))),
            "result: exit 0 in 3.2s — #3 command: cargo test",
        ),
        (
            badly(Some(101), None, Some("error: boom")),
            "result: failed, exit 101: error: boom — #3 command: cargo test",
        ),
        (
            badly(Some(2), Some(Duration::from_millis(1500)), None),
            "result: failed, exit 2 in 1.5s — #3 command: cargo test",
        ),
    ];

    for (result, text) in cases {
        assert_eq!(brief(&ended(call, result)), text);
    }
}

#[test]
fn a_result_of_a_cli_that_records_no_code_says_ok_or_failed_and_never_a_code() {
    let call = "tool call: Read /w/a.rs";
    let cases = [
        (well(None, None), "result: ok — #3 tool call: Read /w/a.rs"),
        (
            well(None, Some(Duration::from_millis(250))),
            "result: ok in 250ms — #3 tool call: Read /w/a.rs",
        ),
        (
            badly(None, None, Some("not found")),
            "result: failed: not found — #3 tool call: Read /w/a.rs",
        ),
        (badly(None, None, None), "result: failed — #3 tool call: Read /w/a.rs"),
    ];

    for (result, text) in cases {
        assert_eq!(brief(&ended(call, result)), text);
    }
}

#[test]
fn a_result_without_a_label_is_its_status_alone() {
    assert_eq!(brief(&ended("", well(Some(0), None))), "result: exit 0");
}

#[test]
fn the_first_line_of_a_failure_is_cut_at_the_limit_unless_the_detail_is_full() {
    let long = "e".repeat(LINE_LIMIT + 5);
    let event = ended("command: x", badly(Some(1), None, Some(&long)));

    assert_eq!(
        brief(&event),
        format!(
            "result: failed, exit 1: {}… (5 characters left out) — #3 command: x",
            "e".repeat(LINE_LIMIT)
        )
    );
    assert_eq!(
        event_text(&event, Detail::Full),
        format!("result: failed, exit 1: {long} — #3 command: x")
    );
}

/// The end of the call at step `call`, labelled `label`.
fn ended_call(call: u32, label: &str) -> ActivityEvent {
    ActivityEvent::Ended {
        call: std::num::NonZeroU32::new(call).expect("a step number"),
        label: label.to_owned(),
        result: well(Some(0), None),
    }
}

#[test]
fn a_result_names_the_step_of_its_call_so_that_equal_labels_are_told_apart() {
    let first = brief(&ended_call(4, "command: cargo test"));
    let second = brief(&ended_call(9, "command: cargo test"));

    assert_eq!(first, "result: exit 0 — #4 command: cargo test");
    assert_eq!(second, "result: exit 0 — #9 command: cargo test");
}

#[test]
fn a_long_label_is_cut_to_the_call_it_names_in_the_brief_text_and_whole_with_the_full_detail() {
    let command = format!("command: {}", "x".repeat(3000));

    let short = brief(&ended_call(2, &command));
    let whole = event_text(&ended_call(2, &command), Detail::Full);

    assert_eq!(
        short,
        format!(
            "result: exit 0 — #2 command: {}… (2929 characters left out)",
            "x".repeat(71)
        )
    );
    assert_eq!(whole, format!("result: exit 0 — #2 {command}"));
}
