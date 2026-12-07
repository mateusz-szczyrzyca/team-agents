//! What each adapter tells of how a call ended: the forms its CLI records — an end with an exit code, an end that
//! failed with its error, a duration, an end whose call was never shown, a call that never ends, two calls open at once.

use std::time::Duration;

use agent_core::cli::{ActivityEvent, CallEnd, CallOutcome, CallResult, EmittedCall, UnseenEnd};
use agent_core::kinds::CliKind;
use agent_runtime::cli::adapter_for;

use crate::support::TestResult;

/// What the lines of a stream showed: the steps and the ends, each in order.
struct Shown {
    /// The steps the lines returned.
    events: Vec<ActivityEvent>,
    /// The ends the parser told after each line.
    ends: Vec<CallEnd>,
}

/// Feeds `lines` to a parser of `kind`, asking for the ends after each line.
fn feed(kind: CliKind, lines: &[&str]) -> TestResult<Shown> {
    let mut parser = adapter_for(kind).parser();
    let mut shown = Shown {
        events: Vec::new(),
        ends: Vec::new(),
    };
    for line in lines {
        shown.events.extend(parser.push_line(line)?);
        shown.ends.extend(parser.take_ends());
    }
    Ok(shown)
}

/// An end of the call at position `call` that went well, with what the CLI recorded of it.
fn ok(call: u64, exit_code: Option<i64>, duration: Option<Duration>) -> CallEnd {
    CallEnd {
        call: EmittedCall(call),
        result: CallResult {
            outcome: CallOutcome::Ok,
            exit_code,
            duration,
            failure: None,
        },
    }
}

/// An end of the call at position `call` that failed, with its first line.
fn failed(call: u64, exit_code: Option<i64>, duration: Option<Duration>, failure: &str) -> CallEnd {
    CallEnd {
        call: EmittedCall(call),
        result: CallResult {
            outcome: CallOutcome::Failed,
            exit_code,
            duration,
            failure: Some(failure.to_owned()),
        },
    }
}

const CODEX_START_1: &str = r#"{"type":"item.started","item":{"id":"item_1","type":"command_execution","command":"cargo test","aggregated_output":"","exit_code":null,"status":"in_progress"}}"#;
const CODEX_START_2: &str = r#"{"type":"item.started","item":{"id":"item_2","type":"command_execution","command":"git status","aggregated_output":"","exit_code":null,"status":"in_progress"}}"#;
const CODEX_END_1_OK: &str = r#"{"type":"item.completed","item":{"id":"item_1","type":"command_execution","command":"cargo test","aggregated_output":"fine\n","exit_code":0,"status":"completed"}}"#;
const CODEX_END_1_FAILED: &str = r#"{"type":"item.completed","item":{"id":"item_1","type":"command_execution","command":"cargo test","aggregated_output":"error: boom\nsecond line","exit_code":101,"status":"failed"}}"#;
const CODEX_END_2_OK: &str = r#"{"type":"item.completed","item":{"id":"item_2","type":"command_execution","command":"git status","aggregated_output":"","exit_code":0,"status":"completed"}}"#;
const CODEX_END_1_NO_CODE: &str = r#"{"type":"item.completed","item":{"id":"item_1","type":"command_execution","command":"cargo test","aggregated_output":"declined by policy\nmore","exit_code":null,"status":"declined"}}"#;
const CODEX_END_9_UNKNOWN: &str = r#"{"type":"item.completed","item":{"id":"item_9","type":"command_execution","command":"ls","aggregated_output":"","exit_code":0,"status":"completed"}}"#;
const CODEX_MCP_OK: &str = r#"{"type":"item.completed","item":{"id":"item_3","type":"mcp_tool_call","server":"serena","tool":"find_symbol","arguments":{"name_path":"x"},"status":"completed"}}"#;
const CODEX_MCP_FAILED: &str = r#"{"type":"item.completed","item":{"id":"item_3","type":"mcp_tool_call","server":"serena","tool":"find_symbol","arguments":{"name_path":"x"},"status":"failed","error":{"message":"no such symbol\nsee the docs"}}}"#;

#[test]
fn codex_tells_the_exit_code_zero_of_a_command_that_ended() -> TestResult {
    let shown = feed(CliKind::Codex, &[CODEX_START_1, CODEX_END_1_OK])?;

    assert_eq!(shown.ends, vec![ok(0, Some(0), None)]);
    Ok(())
}

#[test]
fn codex_tells_the_code_and_the_first_line_of_the_output_of_a_failed_command() -> TestResult {
    let shown = feed(CliKind::Codex, &[CODEX_START_1, CODEX_END_1_FAILED])?;

    assert_eq!(shown.ends, vec![failed(0, Some(101), None, "error: boom")]);
    Ok(())
}

#[test]
fn codex_tells_a_command_that_ended_without_a_code_as_failed_with_no_code() -> TestResult {
    let shown = feed(CliKind::Codex, &[CODEX_START_1, CODEX_END_1_NO_CODE])?;

    assert_eq!(shown.ends, vec![failed(0, None, None, "declined by policy")]);
    Ok(())
}

#[test]
fn codex_pairs_two_commands_open_at_once_by_their_ids() -> TestResult {
    let shown = feed(
        CliKind::Codex,
        &[CODEX_START_1, CODEX_START_2, CODEX_END_2_OK, CODEX_END_1_FAILED],
    )?;

    assert_eq!(
        shown.ends,
        vec![ok(1, Some(0), None), failed(0, Some(101), None, "error: boom")]
    );
    Ok(())
}

#[test]
fn codex_tells_no_end_for_a_command_it_never_showed_or_one_that_never_ends() -> TestResult {
    let unknown = feed(CliKind::Codex, &[CODEX_START_1, CODEX_END_9_UNKNOWN])?;
    let running = feed(CliKind::Codex, &[CODEX_START_1])?;

    assert_eq!((unknown.ends, running.ends), (Vec::new(), Vec::new()));
    Ok(())
}

#[test]
fn codex_tells_the_end_of_an_mcp_call_that_completes_with_its_step() -> TestResult {
    let well = feed(CliKind::Codex, &[CODEX_MCP_OK])?;
    let badly = feed(CliKind::Codex, &[CODEX_MCP_FAILED])?;

    assert_eq!(
        (well.ends, badly.ends),
        (vec![ok(0, None, None)], vec![failed(0, None, None, "no such symbol")])
    );
    Ok(())
}

const CLAUDE_USE_1: &str = r#"{"type":"assistant","message":{"id":"m1","content":[{"type":"tool_use","id":"toolu_1","name":"Bash","input":{"command":"cargo test"}}]}}"#;
const CLAUDE_USE_2: &str = r#"{"type":"assistant","message":{"id":"m2","content":[{"type":"tool_use","id":"toolu_2","name":"Read","input":{"file_path":"/w/a.rs"}}]}}"#;
const CLAUDE_TWO_USES: &str = r#"{"type":"assistant","message":{"id":"m3","content":[{"type":"text","text":"Running both."},{"type":"tool_use","id":"toolu_1","name":"Bash","input":{"command":"ls"}},{"type":"tool_use","id":"toolu_2","name":"Read","input":{"file_path":"/w/a.rs"}}]}}"#;
const CLAUDE_RESULT_1_OK: &str = r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_1","content":"fine","is_error":false}]}}"#;
const CLAUDE_RESULT_1_ABSENT: &str =
    r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_1","content":"fine"}]}}"#;
const CLAUDE_RESULT_1_FAILED: &str = r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_1","content":"Exit code 2\nerror: boom","is_error":true}]}}"#;
const CLAUDE_RESULT_2_BLOCKS: &str = r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_2","content":[{"type":"text","text":"denied\nby policy"}],"is_error":true}]}}"#;
const CLAUDE_RESULT_UNKNOWN: &str = r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_9","content":"x","is_error":false}]}}"#;

#[test]
fn claude_tells_a_tool_result_that_is_not_an_error_as_ok_with_no_code() -> TestResult {
    let flagged = feed(CliKind::Claude, &[CLAUDE_USE_1, CLAUDE_RESULT_1_OK])?;
    let absent = feed(CliKind::Claude, &[CLAUDE_USE_1, CLAUDE_RESULT_1_ABSENT])?;

    assert_eq!(
        (flagged.ends, absent.ends),
        (vec![ok(0, None, None)], vec![ok(0, None, None)])
    );
    Ok(())
}

#[test]
fn claude_tells_the_first_line_of_a_failed_result_and_never_a_code() -> TestResult {
    let shown = feed(CliKind::Claude, &[CLAUDE_USE_1, CLAUDE_RESULT_1_FAILED])?;

    assert_eq!(shown.ends, vec![failed(0, None, None, "Exit code 2")]);
    Ok(())
}

#[test]
fn claude_pairs_two_calls_of_one_message_with_their_results_in_any_order() -> TestResult {
    let shown = feed(
        CliKind::Claude,
        &[CLAUDE_TWO_USES, CLAUDE_RESULT_2_BLOCKS, CLAUDE_RESULT_1_OK],
    )?;

    // The message shows a text, then the two calls: positions 1 and 2.
    assert_eq!(shown.ends, vec![failed(2, None, None, "denied"), ok(1, None, None)]);
    Ok(())
}

#[test]
fn claude_counts_the_calls_of_earlier_lines_in_the_position_of_a_call() -> TestResult {
    let shown = feed(CliKind::Claude, &[CLAUDE_USE_1, CLAUDE_USE_2, CLAUDE_RESULT_2_BLOCKS])?;

    assert_eq!(shown.ends, vec![failed(1, None, None, "denied")]);
    Ok(())
}

#[test]
fn claude_tells_no_end_for_a_result_of_an_unknown_call_or_a_call_without_a_result() -> TestResult {
    let unknown = feed(CliKind::Claude, &[CLAUDE_USE_1, CLAUDE_RESULT_UNKNOWN])?;
    let running = feed(CliKind::Claude, &[CLAUDE_USE_1])?;

    assert_eq!((unknown.ends, running.ends), (Vec::new(), Vec::new()));
    Ok(())
}

const OPENCODE_OK: &str = r#"{"type":"tool_use","sessionID":"ses_1","part":{"tool":"shell","state":{"status":"completed","input":{"command":"ls"},"time":{"start":1000,"end":3500}}}}"#;
const OPENCODE_OK_NO_TIME: &str = r#"{"type":"tool_use","sessionID":"ses_1","part":{"tool":"shell","state":{"status":"completed","input":{"command":"ls"}}}}"#;
const OPENCODE_FAILED: &str = r#"{"type":"tool_use","sessionID":"ses_1","part":{"tool":"read","state":{"status":"error","input":{"filePath":"/w/a"},"error":"not found\nin /w","time":{"start":10,"end":12}}}}"#;
const OPENCODE_RUNNING: &str = r#"{"type":"tool_use","sessionID":"ses_1","part":{"tool":"shell","state":{"status":"running","input":{"command":"sleep 9"}}}}"#;
const OPENCODE_TEXT: &str = r#"{"type":"text","sessionID":"ses_1","part":{"text":"hello"}}"#;

#[test]
fn opencode_tells_ok_with_the_duration_it_records_and_never_a_code() -> TestResult {
    let shown = feed(CliKind::Opencode, &[OPENCODE_OK, OPENCODE_OK_NO_TIME])?;

    assert_eq!(
        shown.ends,
        vec![ok(0, None, Some(Duration::from_millis(2500))), ok(1, None, None)]
    );
    Ok(())
}

#[test]
fn opencode_tells_the_first_line_of_the_error_of_a_failed_call() -> TestResult {
    let shown = feed(CliKind::Opencode, &[OPENCODE_TEXT, OPENCODE_FAILED])?;

    // The text is position 0; the failed call is position 1 and its error step follows it.
    assert_eq!(
        shown.ends,
        vec![failed(1, None, Some(Duration::from_millis(2)), "not found")]
    );
    Ok(())
}

#[test]
fn opencode_tells_no_end_for_a_call_that_is_still_running() -> TestResult {
    let shown = feed(CliKind::Opencode, &[OPENCODE_RUNNING])?;

    assert_eq!(shown.ends, Vec::new());
    Ok(())
}

const AGY_TOOL_DONE: &str = r#"{"event":"step_update","step_update":{"step_index":2,"state":"DONE","step_type":"tool","tool_name":"run_command","duration_seconds":1.5,"tool_info":{"parameters":{"CommandLine":"ls"}}}}"#;
const AGY_TOOL_NO_DURATION: &str = r#"{"event":"step_update","step_update":{"step_index":3,"state":"DONE","step_type":"tool","tool_name":"view_file","tool_info":{"parameters":{"AbsolutePath":"/w/c.rs"}}}}"#;
const AGY_TOOL_FAILED: &str = r#"{"event":"step_update","step_update":{"step_index":4,"state":"DONE","step_type":"tool","tool_name":"view_file","duration_seconds":0.25,"tool_info":{"parameters":{"AbsolutePath":"/w/d.rs"},"error":{"message":"no such file\nat /w/d.rs"}}}}"#;
const AGY_TOOL_ACTIVE: &str = r#"{"event":"step_update","step_update":{"step_index":5,"state":"ACTIVE","step_type":"tool","tool_name":"run_command","tool_info":{"parameters":{"CommandLine":"sleep 9"}}}}"#;

#[test]
fn antigravity_tells_ok_with_the_duration_and_never_a_code() -> TestResult {
    let shown = feed(CliKind::Gemini, &[AGY_TOOL_DONE, AGY_TOOL_NO_DURATION])?;

    assert_eq!(
        shown.ends,
        vec![ok(0, None, Some(Duration::from_millis(1500))), ok(1, None, None)]
    );
    Ok(())
}

#[test]
fn antigravity_tells_the_first_line_of_the_error_of_a_failed_call() -> TestResult {
    let shown = feed(CliKind::Gemini, &[AGY_TOOL_FAILED])?;

    assert_eq!(
        shown.ends,
        vec![failed(0, None, Some(Duration::from_millis(250)), "no such file")]
    );
    Ok(())
}

#[test]
fn antigravity_tells_no_end_for_a_step_that_is_still_active() -> TestResult {
    let shown = feed(CliKind::Gemini, &[AGY_TOOL_ACTIVE])?;

    assert_eq!(shown.ends, Vec::new());
    Ok(())
}

const CODEX_MCP_START: &str = r#"{"type":"item.started","item":{"id":"item_3","type":"mcp_tool_call","server":"serena","tool":"find_symbol","arguments":{"name_path":"x"},"status":"in_progress"}}"#;
const CODEX_FILE_OK: &str = r#"{"type":"item.completed","item":{"id":"item_4","type":"file_change","changes":[{"path":"/w/a.rs","kind":"update"},{"path":"/w/b.rs","kind":"add"}],"status":"completed"}}"#;
const CODEX_FILE_FAILED: &str = r#"{"type":"item.completed","item":{"id":"item_4","type":"file_change","changes":[{"path":"/w/a.rs","kind":"update"}],"status":"failed"}}"#;
const CODEX_WEB_SEARCH: &str =
    r#"{"type":"item.completed","item":{"id":"item_5","type":"web_search","query":"rust lifetimes"}}"#;
const AGY_TOOL_ACTIVE_5: &str = r#"{"event":"step_update","step_update":{"step_index":5,"state":"ACTIVE","step_type":"tool","tool_name":"run_command","tool_info":{"parameters":{"CommandLine":"sleep 9"}}}}"#;
const AGY_TOOL_DONE_5: &str = r#"{"event":"step_update","step_update":{"step_index":5,"state":"DONE","step_type":"tool","tool_name":"run_command","duration_seconds":9.0,"tool_info":{"parameters":{"CommandLine":"sleep 9"}}}}"#;

/// The parser of `kind` after `lines`: the calls it has shown and not seen end.
fn unfinished(kind: CliKind, lines: &[&str]) -> TestResult<Vec<EmittedCall>> {
    let mut parser = adapter_for(kind).parser();
    for line in lines {
        parser.push_line(line)?;
    }
    Ok(parser.unfinished())
}

/// The ends of calls never shown that `lines` of a stream of `kind` told, with the steps the lines returned.
fn unseen(kind: CliKind, lines: &[&str]) -> TestResult<(Vec<ActivityEvent>, Vec<UnseenEnd>)> {
    let mut parser = adapter_for(kind).parser();
    let mut events = Vec::new();
    let mut ends = Vec::new();
    for line in lines {
        events.extend(parser.push_line(line)?);
        ends.extend(parser.take_unseen_ends());
    }
    Ok((events, ends))
}

#[test]
fn codex_tells_a_command_whose_start_it_never_showed_with_its_end_and_returns_no_step_for_it() -> TestResult {
    let (events, ends) = unseen(CliKind::Codex, &[CODEX_END_9_UNKNOWN])?;

    assert_eq!(events, Vec::new());
    assert_eq!(
        ends,
        vec![UnseenEnd {
            call: ActivityEvent::Command("ls".to_owned()),
            result: ok(0, Some(0), None).result,
        }]
    );
    Ok(())
}

#[test]
fn codex_ends_every_file_change_and_web_search_it_completes() -> TestResult {
    let files = feed(CliKind::Codex, &[CODEX_FILE_OK])?;
    let refused = feed(CliKind::Codex, &[CODEX_FILE_FAILED])?;
    let search = feed(CliKind::Codex, &[CODEX_WEB_SEARCH])?;

    assert_eq!(files.events.len(), 2);
    assert_eq!(files.ends, vec![ok(0, None, None), ok(1, None, None)]);
    assert_eq!(refused.ends, vec![failed(0, None, None, "failed")]);
    assert_eq!(
        search.events,
        vec![ActivityEvent::ToolCall {
            name: "web_search".to_owned(),
            summary: "rust lifetimes".to_owned()
        }]
    );
    assert_eq!(search.ends, vec![ok(0, None, None)]);
    Ok(())
}

#[test]
fn codex_shows_an_mcp_call_when_it_starts_and_ends_that_step_when_it_completes() -> TestResult {
    let started = feed(CliKind::Codex, &[CODEX_MCP_START])?;
    let ended = feed(CliKind::Codex, &[CODEX_MCP_START, CODEX_MCP_OK])?;

    assert_eq!((started.events.len(), started.ends), (1, Vec::new()));
    assert_eq!((ended.events.len(), ended.ends), (1, vec![ok(0, None, None)]));
    Ok(())
}

#[test]
fn claude_tells_a_result_whose_call_it_never_showed_with_its_end_and_returns_no_step_for_it() -> TestResult {
    let (events, ends) = unseen(CliKind::Claude, &[CLAUDE_RESULT_UNKNOWN])?;

    assert_eq!(events, Vec::new());
    assert_eq!(
        ends,
        vec![UnseenEnd {
            call: ActivityEvent::ToolCall {
                name: "tool".to_owned(),
                summary: "call toolu_9, whose start the stream did not show".to_owned()
            },
            result: ok(0, None, None).result,
        }]
    );
    Ok(())
}

#[test]
fn antigravity_shows_an_active_tool_once_and_ends_that_step_when_it_is_done() -> TestResult {
    let active = feed(CliKind::Gemini, &[AGY_TOOL_ACTIVE_5, AGY_TOOL_ACTIVE_5])?;
    let done = feed(CliKind::Gemini, &[AGY_TOOL_ACTIVE_5, AGY_TOOL_DONE_5])?;

    assert_eq!((active.events.len(), active.ends), (1, Vec::new()));
    assert_eq!(
        (done.events.len(), done.ends),
        (1, vec![ok(0, None, Some(Duration::from_secs(9)))])
    );
    Ok(())
}

#[test]
fn a_parser_tells_the_calls_still_open_when_the_stream_is_over() -> TestResult {
    assert_eq!(
        unfinished(CliKind::Codex, &[CODEX_START_1, CODEX_START_2])?,
        vec![EmittedCall(0), EmittedCall(1)]
    );
    assert_eq!(
        unfinished(CliKind::Codex, &[CODEX_START_1, CODEX_START_2, CODEX_END_1_OK])?,
        vec![EmittedCall(1)]
    );
    assert_eq!(unfinished(CliKind::Claude, &[CLAUDE_USE_1])?, vec![EmittedCall(0)]);
    assert_eq!(unfinished(CliKind::Gemini, &[AGY_TOOL_ACTIVE_5])?, vec![EmittedCall(0)]);
    assert_eq!(unfinished(CliKind::Opencode, &[OPENCODE_OK])?, Vec::new());
    Ok(())
}

#[test]
fn a_tool_call_keeps_its_arguments_whole_up_to_a_large_limit_so_that_the_full_log_can_show_them() -> TestResult {
    let long = "x".repeat(3000);
    let claude = format!(
        r#"{{"type":"assistant","message":{{"id":"m1","content":[{{"type":"tool_use","id":"toolu_1","name":"Custom","input":{{"zzz":"{long}"}}}}]}}}}"#
    );
    let bus = format!(
        r#"{{"type":"assistant","message":{{"id":"m2","content":[{{"type":"tool_use","id":"toolu_2","name":"mcp__agentbus__board_add","input":{{"zzz":"{long}"}}}}]}}}}"#
    );

    let shown = feed(CliKind::Claude, &[&claude, &bus])?;

    assert_eq!(
        shown.events,
        vec![
            ActivityEvent::ToolCall {
                name: "Custom".to_owned(),
                summary: format!(r#"{{"zzz":"{long}"}}"#),
            },
            ActivityEvent::BusCall {
                tool: "board_add".to_owned(),
                arguments: format!(r#"{{"zzz":"{long}"}}"#),
            },
        ]
    );
    Ok(())
}

#[test]
fn a_tool_call_is_not_cut_by_the_adapter_so_that_redaction_sees_the_whole_text_and_the_full_log_shows_it() -> TestResult
{
    let huge = "y".repeat(30_000);
    let claude = format!(
        r#"{{"type":"assistant","message":{{"id":"m1","content":[{{"type":"tool_use","id":"toolu_1","name":"Custom","input":{{"zzz":"{huge}"}}}}]}}}}"#
    );
    let bus = format!(
        r#"{{"type":"assistant","message":{{"id":"m2","content":[{{"type":"tool_use","id":"toolu_2","name":"mcp__agentbus__board_add","input":{{"zzz":"{huge}"}}}}]}}}}"#
    );

    let shown = feed(CliKind::Claude, &[&claude, &bus])?;

    assert_eq!(
        shown.events,
        vec![
            ActivityEvent::ToolCall {
                name: "Custom".to_owned(),
                summary: format!(r#"{{"zzz":"{huge}"}}"#),
            },
            ActivityEvent::BusCall {
                tool: "board_add".to_owned(),
                arguments: format!(r#"{{"zzz":"{huge}"}}"#),
            },
        ]
    );
    Ok(())
}
