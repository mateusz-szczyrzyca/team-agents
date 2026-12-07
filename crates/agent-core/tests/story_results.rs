//! What the story of a round says of a call and how it ended: the step of a result after the step of its call, a command
//! whole on one line, and with the whole view nothing cut at all.

#[cfg(test)]
#[path = "support/story_world.rs"]
#[expect(
    dead_code,
    reason = "the builder is shared with tests that use all of it; this file needs one team, one round and one run"
)]
mod story_world;

#[cfg(test)]
mod story_results {
    use std::time::Duration;

    use agent_core::cli::{ActivityEvent, CallOutcome, CallResult};
    use agent_core::history::{Cut, Record, SequencedRecord, Step};
    use agent_core::story::{PromptView, Selection, StepView, StoryOptions, json_lines, render};

    use super::story_world::{Written, at, number, round, run, team};

    /// The story's options with `steps`.
    fn options(steps: StepView) -> StoryOptions {
        StoryOptions {
            prompts: PromptView::Preview,
            steps,
        }
    }

    /// A round with one run whose steps are `events`, numbered from 1.
    fn with_steps(events: Vec<ActivityEvent>) -> Vec<SequencedRecord> {
        let mut written = Written::default();
        written.team(&team(1), 0);
        written.round(&team(1), &round(1), 1);
        written.run(&team(1), &[round(1)], 1, 2, "prompt", 0);
        for (index, event) in (1_u32..).zip(events) {
            let step = Step {
                run: run(1),
                number: number(index),
                at: at(10 + index),
                event,
            };
            written.add(
                &team(1),
                10 + index,
                &[round(1)],
                Record::Step(Box::new(step)),
                Cut::default(),
            );
        }
        written.records
    }

    /// The end of the call at step `call`.
    fn ended(call: u32, label: &str, result: CallResult) -> ActivityEvent {
        ActivityEvent::Ended {
            call: number(call),
            label: label.to_owned(),
            result,
        }
    }

    fn story(records: &[SequencedRecord], steps: StepView) -> String {
        render(records, &Selection::Round(round(1)), options(steps))
    }

    #[test]
    fn a_command_and_its_result_are_told_with_the_exit_code_also_zero_and_the_first_line_of_a_failure() {
        let records = with_steps(vec![
            ActivityEvent::Command("cargo test".to_owned()),
            ended(
                1,
                "command: cargo test",
                CallResult {
                    outcome: CallOutcome::Ok,
                    exit_code: Some(0),
                    duration: Some(Duration::from_millis(1500)),
                    failure: None,
                },
            ),
            ActivityEvent::Command("cargo build".to_owned()),
            ended(
                3,
                "command: cargo build",
                CallResult {
                    outcome: CallOutcome::Failed,
                    exit_code: Some(101),
                    duration: None,
                    failure: Some("error: boom".to_owned()),
                },
            ),
            ActivityEvent::ToolCall {
                name: "Read".to_owned(),
                summary: "/w/a.rs".to_owned(),
            },
            ended(
                5,
                "tool call: Read /w/a.rs",
                CallResult {
                    outcome: CallOutcome::Ok,
                    exit_code: None,
                    duration: None,
                    failure: None,
                },
            ),
        ]);

        let text = story(&records, StepView::Listed);

        assert!(text.contains("steps (6):\n"), "{text}");
        assert!(
            text.contains("2. 2026-11-11T19:30:12Z result: exit 0 in 1.5s — #1 command: cargo test\n"),
            "{text}"
        );
        assert!(
            text.contains("4. 2026-11-11T19:30:14Z result: failed, exit 101: error: boom — #3 command: cargo build\n"),
            "{text}"
        );
        assert!(
            text.contains("6. 2026-11-11T19:30:16Z result: ok — #5 tool call: Read /w/a.rs\n"),
            "{text}"
        );
    }

    #[test]
    fn a_command_is_whole_on_one_line_and_the_whole_view_cuts_nothing() {
        let long = format!("echo {}\nline two", "x".repeat(3000));
        let records = with_steps(vec![ActivityEvent::Command(long.clone())]);

        let listed = story(&records, StepView::Listed);
        let whole = story(&records, StepView::Whole);

        let escaped = long.replace('\n', "\\n");
        assert!(listed.contains("command: echo xxxxxxxx"), "{listed}");
        assert!(listed.contains("characters left out)\n"), "{listed}");
        assert!(!listed.contains(&escaped), "the listed view cuts above the limit");
        assert!(
            whole.contains(&format!("command: {escaped}\n")),
            "the whole view is whole"
        );
        assert!(!whole.contains("characters left out"), "{whole}");
    }

    #[test]
    fn json_carries_the_exit_code_as_a_field() {
        let records = with_steps(vec![
            ActivityEvent::Command("true".to_owned()),
            ended(
                1,
                "command: true",
                CallResult {
                    outcome: CallOutcome::Ok,
                    exit_code: Some(0),
                    duration: None,
                    failure: None,
                },
            ),
        ]);

        let lines = json_lines(&records, &Selection::Round(round(1))).join("\n");

        assert!(lines.contains("\"exit_code\":0"), "{lines}");
        assert!(lines.contains("\"outcome\":\"ok\""), "{lines}");
    }
}
