//! A step in the text of the log: a command whole to the limit, with the mark of what was left out, and the result of
//! a call after it; `--full` cuts nothing.

use std::num::NonZeroU32;
use std::time::Duration;

use agent_core::cli::{ActivityEvent, CallOutcome, CallResult};
use agent_core::history::{AgentIdentity, RunStart, RunWhy, Step};
use agent_core::kinds::{CliKind, Role, Tier};
use agent_core::log::render::event::Detail;
use agent_core::state::Timestamp;

use crate::commands::log::steps::TimedStep;
use crate::commands::log::timeline::Timeline;

/// A time in the run, `second` after 12:50:00 UTC.
fn at(second: u32) -> Timestamp {
    format!("2026-11-21T12:50:{second:02}Z")
        .parse()
        .expect("a literal time is valid")
}

/// The step `number` of a run, at `second`, with `event`.
fn timed(number: u32, second: u32, event: ActivityEvent) -> TimedStep {
    TimedStep {
        step: Step {
            run: "run-20261121-132909-0001".parse().expect("a literal id is valid"),
            number: NonZeroU32::new(number).expect("a step number is not zero"),
            at: at(second),
            event,
        },
        run: RunStart {
            run: "run-20261121-132909-0001".parse().expect("a literal id is valid"),
            team: "team-20261121-132909-4qem".parse().expect("a literal id is valid"),
            task: "task-20261121-132909-ummt".parse().expect("a literal id is valid"),
            at: at(0),
            agent: AgentIdentity {
                name: "inv-claude-sonnet".to_owned(),
                tier: Tier::Normal,
                cli: CliKind::Codex,
                model: None,
            },
            role: Role::Solo,
            rounds: Vec::new(),
            why: RunWhy::FirstRun,
            prompt: String::new(),
            worktree: "/home/example/work".parse().expect("a literal path is valid"),
            branch: "agents/example/task".parse().expect("a literal branch is valid"),
            session: None,
        },
        at: at(second),
    }
}

/// The text of `steps` with `detail`.
fn text(steps: Vec<TimedStep>, detail: Detail) -> String {
    let mut timeline = Timeline::new(Vec::new(), steps, Vec::new());
    timeline.detail = detail;
    timeline.newest(100)
}

#[test]
fn a_command_is_whole_to_the_limit_and_its_cut_says_how_much_was_left_out() {
    let command = "x".repeat(2000 + 7);

    let brief = text(
        vec![timed(1, 5, ActivityEvent::Command(command.clone()))],
        Detail::Brief,
    );
    let at_limit = text(
        vec![timed(1, 5, ActivityEvent::Command("y".repeat(2000)))],
        Detail::Brief,
    );

    assert!(
        brief.contains(&format!("command: {}… (7 characters left out)\n", "x".repeat(2000))),
        "{brief}"
    );
    assert!(
        at_limit.contains(&format!("command: {}\n", "y".repeat(2000))),
        "{at_limit}"
    );
}

#[test]
fn the_full_detail_prints_a_command_of_three_thousand_characters_whole() {
    let command = "x".repeat(3000);

    let full = text(vec![timed(1, 5, ActivityEvent::Command(command.clone()))], Detail::Full);

    assert!(full.contains(&format!("command: {command}\n")), "{full}");
}

#[test]
fn the_result_of_a_call_follows_it_with_its_exit_code() {
    let steps = vec![
        timed(1, 5, ActivityEvent::Command("cargo test".to_owned())),
        timed(
            2,
            7,
            ActivityEvent::Ended {
                call: NonZeroU32::MIN,
                label: "command: cargo test".to_owned(),
                result: CallResult {
                    outcome: CallOutcome::Ok,
                    exit_code: Some(0),
                    duration: Some(Duration::from_millis(2100)),
                    failure: None,
                },
            },
        ),
    ];

    let lines: Vec<String> = text(steps, Detail::Brief).lines().map(str::to_owned).collect();

    assert_eq!(lines.len(), 3, "{lines:?}");
    assert!(
        lines[1].ends_with("2026-11-21T12:50:05Z #1 command: cargo test"),
        "{lines:?}"
    );
    assert!(
        lines[2].ends_with("2026-11-21T12:50:07Z result: exit 0 in 2.1s — #1 command: cargo test"),
        "{lines:?}"
    );
}
