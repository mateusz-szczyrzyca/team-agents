//! A completion the stream repeats — a replayed line, a restarted stream — is told once: the second one of a call that
//! already ended makes neither a step nor an end, and is not taken for the end of a call the stream never showed.

use agent_core::cli::{ActivityEvent, CallEnd, UnseenEnd};
use agent_core::kinds::CliKind;
use agent_runtime::cli::adapter_for;

use crate::support::TestResult;

/// What a stream told: its steps, its ends and its ends of calls never shown.
#[derive(Debug, PartialEq)]
struct Told {
    /// The steps the lines returned.
    events: Vec<ActivityEvent>,
    /// The ends of calls shown.
    ends: Vec<CallEnd>,
    /// The ends of calls never shown.
    unseen: Vec<UnseenEnd>,
}

/// Feeds `lines` to a parser of `kind` and collects all it tells after each line.
fn tell(kind: CliKind, lines: &[&str]) -> TestResult<Told> {
    let mut parser = adapter_for(kind).parser();
    let mut told = Told {
        events: Vec::new(),
        ends: Vec::new(),
        unseen: Vec::new(),
    };
    for line in lines {
        told.events.extend(parser.push_line(line)?);
        told.ends.extend(parser.take_ends());
        told.unseen.extend(parser.take_unseen_ends());
    }
    Ok(told)
}

const CODEX_START: &str = r#"{"type":"item.started","item":{"id":"item_1","type":"command_execution","command":"cargo test","aggregated_output":"","exit_code":null,"status":"in_progress"}}"#;
const CODEX_END_OK: &str = r#"{"type":"item.completed","item":{"id":"item_1","type":"command_execution","command":"cargo test","aggregated_output":"fine\n","exit_code":0,"status":"completed"}}"#;
const CODEX_END_FAILED: &str = r#"{"type":"item.completed","item":{"id":"item_1","type":"command_execution","command":"cargo test","aggregated_output":"error: boom","exit_code":101,"status":"failed"}}"#;
const CODEX_MCP_START: &str = r#"{"type":"item.started","item":{"id":"item_3","type":"mcp_tool_call","server":"serena","tool":"find_symbol","arguments":{"name_path":"x"},"status":"in_progress"}}"#;
const CODEX_MCP_END: &str = r#"{"type":"item.completed","item":{"id":"item_3","type":"mcp_tool_call","server":"serena","tool":"find_symbol","arguments":{"name_path":"x"},"status":"completed"}}"#;
const CLAUDE_USE: &str = r#"{"type":"assistant","message":{"id":"m1","content":[{"type":"tool_use","id":"toolu_1","name":"Bash","input":{"command":"cargo test"}}]}}"#;
const CLAUDE_RESULT_OK: &str = r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_1","content":"fine","is_error":false}]}}"#;
const CLAUDE_RESULT_FAILED: &str = r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_1","content":"Exit code 2\nerror: boom","is_error":true}]}}"#;
const AGY_ACTIVE: &str = r#"{"event":"step_update","step_update":{"step_index":5,"state":"ACTIVE","step_type":"tool","tool_name":"run_command","tool_info":{"parameters":{"CommandLine":"sleep 9"}}}}"#;
const AGY_DONE: &str = r#"{"event":"step_update","step_update":{"step_index":5,"state":"DONE","step_type":"tool","tool_name":"run_command","duration_seconds":9.0,"tool_info":{"parameters":{"CommandLine":"sleep 9"}}}}"#;

/// Each row: the CLI, the lines before the repeated one, and the line the stream repeats.
const REPEATS: [(CliKind, &[&str], &str); 6] = [
    (CliKind::Codex, &[CODEX_START], CODEX_END_OK),
    (CliKind::Codex, &[CODEX_START], CODEX_END_FAILED),
    (CliKind::Codex, &[CODEX_MCP_START], CODEX_MCP_END),
    (CliKind::Claude, &[CLAUDE_USE], CLAUDE_RESULT_OK),
    (CliKind::Claude, &[CLAUDE_USE], CLAUDE_RESULT_FAILED),
    (CliKind::Gemini, &[AGY_ACTIVE], AGY_DONE),
];

#[test]
fn a_completion_the_stream_repeats_tells_nothing_the_second_time() -> TestResult {
    for (kind, before, repeated) in REPEATS {
        let mut once: Vec<&str> = before.to_vec();
        once.push(repeated);
        let mut twice = once.clone();
        twice.push(repeated);

        let (once_told, twice_told) = (tell(kind, &once)?, tell(kind, &twice)?);

        assert_eq!(twice_told, once_told, "{kind:?}: {repeated}");
        assert_eq!(twice_told.unseen, Vec::new(), "{kind:?}: {repeated}");
    }
    Ok(())
}

/// Each row: the CLI and a completion whose start the stream never showed.
const UNSEEN_REPEATS: [(CliKind, &str); 4] = [
    (CliKind::Codex, CODEX_END_OK),
    (CliKind::Codex, CODEX_END_FAILED),
    (CliKind::Codex, CODEX_MCP_END),
    (CliKind::Claude, CLAUDE_RESULT_OK),
];

#[test]
fn a_completion_of_a_call_never_shown_is_told_once_when_the_stream_repeats_it() -> TestResult {
    for (kind, line) in UNSEEN_REPEATS {
        let once = tell(kind, &[line])?;
        let twice = tell(kind, &[line, line])?;

        assert_eq!(twice, once, "{kind:?}: {line}");
    }
    Ok(())
}

#[test]
fn a_failed_completion_of_a_call_never_shown_is_told_once_when_the_stream_repeats_it() -> TestResult {
    let once = tell(CliKind::Claude, &[CLAUDE_RESULT_FAILED])?;
    let twice = tell(CliKind::Claude, &[CLAUDE_RESULT_FAILED, CLAUDE_RESULT_FAILED])?;

    assert_eq!(twice, once);
    Ok(())
}
