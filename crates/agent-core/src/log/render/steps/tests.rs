//! The line of a step: each kind of step, for each CLI's recorded form, with one and with two agents followed.

use std::num::NonZeroU32;

use crate::cli::ActivityEvent;
use crate::config::AbsolutePath;
use crate::history::{AgentIdentity, RunStart, RunWhy, Step};
use crate::ids::{AgentName, RunId, TaskId, TeamId};
use crate::kinds::{CliKind, Role, Tier};
use crate::local_time::Zone;
use crate::log::render::steps::step_line;
use crate::log::render::steps::step_line_in;
use crate::protocol::{Client, ControlAction};
use time::UtcOffset;

/// The time of every step of the table.
const AT: &str = "2026-11-21T12:50:32Z";

/// The start of the run of `agent`, on `cli` and `task`.
fn start(agent: &str, cli: CliKind, task: &str) -> RunStart {
    RunStart {
        run: "run-20261121-132909-2fqp"
            .parse::<RunId>()
            .expect("a literal id is valid"),
        team: "team-20261121-132909-4qem"
            .parse::<TeamId>()
            .expect("a literal id is valid"),
        task: task.parse::<TaskId>().expect("a literal id is valid"),
        at: "2026-11-21T12:50:00Z".parse().expect("a literal time is valid"),
        agent: AgentIdentity {
            name: agent.to_owned(),
            tier: Tier::Normal,
            cli,
            model: None,
        },
        role: Role::Solo,
        rounds: Vec::new(),
        why: RunWhy::FirstRun,
        prompt: String::new(),
        worktree: "/home/example/worktrees/example/task"
            .parse::<AbsolutePath>()
            .expect("a literal path is valid"),
        branch: "agents/example/task".parse().expect("a literal branch is valid"),
        session: None,
    }
}

/// The `number`th step of a run, with `event`.
fn step(event: ActivityEvent, number: u32) -> Step {
    Step {
        run: "run-20261121-132909-2fqp".parse().expect("a literal id is valid"),
        number: NonZeroU32::new(number).expect("a step number starts at one"),
        at: AT.parse().expect("a literal time is valid"),
        event,
    }
}

/// The name of an agent.
fn agent(name: &str) -> AgentName {
    name.parse().expect("a literal name is valid")
}

#[test]
fn step_line_names_its_agent_beside_another_and_tells_each_kind_of_step_for_each_cli() {
    let whole = "y".repeat(300);
    let multibyte = format!("{}…", "ż".repeat(120));
    let rows: Vec<(&str, ActivityEvent, String)> = vec![
        (
            "inv-claude-sonnet",
            ActivityEvent::Text("I read the log command.\nThen I wrote the line.".to_owned()),
            "inv-claude-sonnet I read the log command.…".to_owned(),
        ),
        (
            "inv-claude-sonnet",
            ActivityEvent::Command("cargo test -p agent log".to_owned()),
            "inv-claude-sonnet command: cargo test -p agent log".to_owned(),
        ),
        (
            "codex-1",
            ActivityEvent::Command("y".repeat(300)),
            format!("codex-1 command: {whole}"),
        ),
        (
            "agy-1",
            ActivityEvent::FileEdit {
                path: "crates/agent/src/commands/log/rows.rs".to_owned(),
            },
            "agy-1 file edit: crates/agent/src/commands/log/rows.rs".to_owned(),
        ),
        (
            "oc-1",
            ActivityEvent::ToolCall {
                name: "read_file".to_owned(),
                summary: "crates/agent/src/commands/log/rows.rs".to_owned(),
            },
            "oc-1 tool call: read_file crates/agent/src/commands/log/rows.rs".to_owned(),
        ),
        (
            "inv-claude-sonnet",
            ActivityEvent::BusCall {
                tool: "send_message".to_owned(),
                arguments: "to=inv-claude-sonnet wake=false".to_owned(),
            },
            "inv-claude-sonnet bus call: send_message to=inv-claude-sonnet wake=false".to_owned(),
        ),
        (
            "codex-1",
            ActivityEvent::Error("error: no such crate".to_owned()),
            "codex-1 error: error: no such crate".to_owned(),
        ),
        (
            "inv-claude-sonnet",
            ActivityEvent::Info("model claude-sonnet-5".to_owned()),
            "inv-claude-sonnet info: model claude-sonnet-5".to_owned(),
        ),
        (
            "agy-1",
            ActivityEvent::Control {
                action: ControlAction::Pause,
                by: Client::Cli,
            },
            "agy-1 control: pause from the terminal".to_owned(),
        ),
        (
            "codex-1",
            ActivityEvent::Text("ż".repeat(200)),
            format!("codex-1 {multibyte}"),
        ),
    ];
    let mut number = 0_u32;
    for cli in [CliKind::Claude, CliKind::Codex, CliKind::Gemini, CliKind::Opencode] {
        for (who, event, rest) in &rows {
            number = number.checked_add(1).expect("the table is short");
            let run = start(who, cli, "task-20261121-132909-ummt");
            let line = step_line(
                &step(event.clone(), number),
                Some(&run),
                &[agent(who), agent("codex-1")],
            );
            let is_call = matches!(
                event,
                ActivityEvent::Command(_)
                    | ActivityEvent::FileEdit { .. }
                    | ActivityEvent::ToolCall { .. }
                    | ActivityEvent::BusCall { .. }
            );
            let expected = if is_call {
                rest.replacen(&format!("{who} "), &format!("{who} #{number} "), 1)
            } else {
                rest.clone()
            };
            assert_eq!(line, format!("{AT} {expected}"), "{cli:?} {event:?}");
        }
    }
}

#[test]
fn the_end_of_a_call_is_told_as_each_cli_records_it_with_one_agent_and_with_two() {
    // What the adapters give today: Codex turns a command that exited with a code other than 0 into an error naming the
    // code and the command; Claude Code, OpenCode and Antigravity give the text of the error of a failed call. No CLI
    // gives a step for an exit code 0: the result of a call that went well is not recorded as a step.
    let rows: Vec<(&str, CliKind, ActivityEvent, &str)> = vec![
        (
            "codex-1",
            CliKind::Codex,
            ActivityEvent::Error("exit 101: /usr/bin/bash -lc 'cargo test'".to_owned()),
            "error: exit 101: /usr/bin/bash -lc 'cargo test'",
        ),
        (
            "inv-claude-sonnet",
            CliKind::Claude,
            ActivityEvent::Error("Exit code 1\nfatal: not a git repository".to_owned()),
            "error: Exit code 1\\nfatal: not a git repository",
        ),
        (
            "opencode-1",
            CliKind::Opencode,
            ActivityEvent::Error("Invalid arguments for tool \"shell\":\n- command: Missing key".to_owned()),
            "error: Invalid arguments for tool \"shell\":\\n- command: Missing key",
        ),
        (
            "gemini-1",
            CliKind::Gemini,
            ActivityEvent::Error("tool call failed: permission denied".to_owned()),
            "error: tool call failed: permission denied",
        ),
    ];
    for (name, cli, event, expected) in &rows {
        let run = start(name, *cli, "task-20261121-132909-8cgk");
        let alone = step_line(&step(event.clone(), 3), Some(&run), &[agent(name)]);
        let beside = step_line(&step(event.clone(), 3), Some(&run), &[agent(name), agent("other-1")]);
        assert_eq!(alone, format!("{AT} {expected}"));
        assert_eq!(beside, format!("{AT} {name} {expected}"));
    }
}

#[test]
fn step_line_in_writes_the_time_of_the_step_in_the_zone_given() {
    let zone = Zone::Fixed(UtcOffset::from_hms(-5, 0, 0).expect("a literal offset is valid"));
    let line = step_line_in(
        &step(ActivityEvent::Command("cargo test".to_owned()), 1),
        Some(&start(
            "inv-claude-sonnet",
            CliKind::Claude,
            "task-20261121-132909-ummt",
        )),
        &[],
        &zone,
    );
    assert_eq!(line, "2026-11-21 07:50:32 #1 command: cargo test");
}

#[test]
fn the_line_of_a_call_names_its_step_in_both_details_so_that_its_result_can_be_found() {
    use crate::log::render::event::Detail;
    use crate::log::render::steps::step_line_with;

    let cases = [
        (
            ActivityEvent::Command("cargo test".to_owned()),
            "#7 command: cargo test",
        ),
        (ActivityEvent::Text("hello".to_owned()), "hello"),
    ];
    let numbered = [
        ("2026-11-21T12:50:32Z #7 command: cargo test"),
        ("2026-11-21T12:50:32Z hello"),
    ];

    for ((event, brief), full) in cases.into_iter().zip(numbered) {
        let step = step(event, 7);

        let brief_line = step_line_with(&step, None, &[], &Zone::Utc, Detail::Brief);
        let full_line = step_line_with(&step, None, &[], &Zone::Utc, Detail::Full);

        assert_eq!(brief_line, format!("{AT} {brief}"));
        assert_eq!(full_line, full);
    }
}

#[test]
fn the_brief_line_of_a_call_names_its_step_so_that_two_equal_commands_are_told_apart() {
    use crate::log::render::event::Detail;
    use crate::log::render::steps::step_line_with;

    let first = step(ActivityEvent::Command("cargo test".to_owned()), 7);
    let second = step(ActivityEvent::Command("cargo test".to_owned()), 8);

    let first_line = step_line_with(&first, None, &[], &Zone::Utc, Detail::Brief);
    let second_line = step_line_with(&second, None, &[], &Zone::Utc, Detail::Brief);

    assert_eq!(first_line, format!("{AT} #7 command: cargo test"));
    assert_eq!(second_line, format!("{AT} #8 command: cargo test"));
}

#[test]
fn only_a_command_or_a_tool_call_carries_the_mark_of_its_step() {
    use crate::cli::{CallOutcome, CallResult};
    use crate::log::render::steps::call_mark;

    let number = NonZeroU32::new(12).expect("a step number starts at one");
    let cases = [
        (ActivityEvent::Command("cargo test".to_owned()), Some("#12")),
        (
            ActivityEvent::FileEdit {
                path: "src/lib.rs".to_owned(),
            },
            Some("#12"),
        ),
        (
            ActivityEvent::BusCall {
                tool: "send_message".to_owned(),
                arguments: "to=all".to_owned(),
            },
            Some("#12"),
        ),
        (
            ActivityEvent::ToolCall {
                name: "read_file".to_owned(),
                summary: "src/lib.rs".to_owned(),
            },
            Some("#12"),
        ),
        (ActivityEvent::Text("hello".to_owned()), None),
        (
            ActivityEvent::Ended {
                call: number,
                label: "cargo test".to_owned(),
                result: CallResult {
                    outcome: CallOutcome::Ok,
                    exit_code: Some(0),
                    duration: None,
                    failure: None,
                },
            },
            None,
        ),
        (ActivityEvent::Error("no such crate".to_owned()), None),
        (ActivityEvent::Info("model m".to_owned()), None),
        (
            ActivityEvent::Control {
                action: ControlAction::Pause,
                by: Client::Cli,
            },
            None,
        ),
    ];

    for (event, expected) in cases {
        let mark = call_mark(&step(event.clone(), 12));

        assert_eq!(mark.as_deref(), expected, "{event:?}");
    }
}
