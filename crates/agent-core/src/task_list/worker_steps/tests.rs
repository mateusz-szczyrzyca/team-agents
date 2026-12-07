//! Task-file worker-step grammar and physical-line diagnostics.

use super::*;

fn list(body: &str) -> TaskList {
    TaskList::parse(&format!("Brief.\n\n1. Feature\n[ ] 1.1 Item\n{body}")).unwrap()
}

fn number(value: u16) -> NonZeroU16 {
    NonZeroU16::new(value).unwrap()
}

#[test]
fn reads_the_two_worker_steps_from_the_task_file_example() {
    let task = list(
        "    Worker steps:\n\
         \x20   - W1 Add the rows of the three new log events\n\
         \x20     Files: docs/log.md\n\
         \x20     Check: grep -q worker_step_given docs/log.md\n\
         \x20   - W2 Add the two keys to the example configuration\n\
         \x20     Files: config/agents.example.toml\n\
         \x20     Check: grep -q steps_per_task config/agents.example.toml\n\
         \x20     After: W1\n",
    );
    assert_eq!(
        task.worker_steps("1.1".parse().unwrap()),
        Ok(vec![
            WorkerStepSpec {
                number: number(1),
                title: "Add the rows of the three new log events".to_owned(),
                files: "docs/log.md".to_owned(),
                check: "grep -q worker_step_given docs/log.md".to_owned(),
                after: vec![],
            },
            WorkerStepSpec {
                number: number(2),
                title: "Add the two keys to the example configuration".to_owned(),
                files: "config/agents.example.toml".to_owned(),
                check: "grep -q steps_per_task config/agents.example.toml".to_owned(),
                after: vec![number(1)],
            },
        ])
    );
}

#[test]
fn errors_name_the_problem_and_the_physical_line_of_the_whole_list() {
    let cases = [
        ("    - W1", 6, WorkerStepsProblem::NoTitle),
        ("    - Rename it", 6, WorkerStepsProblem::NotNumbered),
        (
            "    - W1 First\n      Files: a\n      Check: true\n    - W1 Again",
            9,
            WorkerStepsProblem::NumberTwice,
        ),
        ("    - W1 First\n      Check: true", 6, WorkerStepsProblem::NoFiles),
        ("    - W1 First\n      Files: a", 6, WorkerStepsProblem::NoCheck),
        (
            "    - W1 First\n      Files: a\n      Check: reviewer",
            8,
            WorkerStepsProblem::ReviewerCheck,
        ),
        (
            "    - W1 First\n      Files: a\n      Check: true\n      After: W9",
            9,
            WorkerStepsProblem::AfterUnknown(number(9)),
        ),
        (
            "    - W1 First\n      Files: a\n      Check: true\n      After: W2\n    - W2 Second\n      Files: b\n      Check: true",
            9,
            WorkerStepsProblem::AfterLater(number(2)),
        ),
        (
            "    - W1 First\n      Files: a\n      Check: true\n      Surprise: text",
            9,
            WorkerStepsProblem::UnknownLine,
        ),
    ];
    for (body, line, problem) in cases {
        let task = list(&format!("    Worker steps:\n{body}\n"));
        assert_eq!(
            task.worker_steps("1.1".parse().unwrap()),
            Err(WorkerStepsError {
                line: NonZeroUsize::new(line).unwrap(),
                problem,
            }),
            "{body}",
        );
    }
}

#[test]
fn an_item_without_a_block_and_an_unknown_item_have_no_worker_steps() {
    let task = list("    Ordinary prose.\n");
    assert_eq!(task.worker_steps("1.1".parse().unwrap()), Ok(vec![]));
    assert_eq!(task.worker_steps("9.9".parse().unwrap()), Ok(vec![]));
}

#[test]
fn the_block_ends_before_expected_result_at_the_items_indentation() {
    let task = list(
        "    Worker steps:\n      - W1 Zażółć 世界\n        Files: docs/guide.md\n        Check: true\n    Expected result:\n    - Prose after the block.\n    Checks:\n    - Review the result.\n",
    );
    assert_eq!(
        task.worker_steps("1.1".parse().unwrap()),
        Ok(vec![WorkerStepSpec {
            number: number(1),
            title: "Zażółć 世界".to_owned(),
            files: "docs/guide.md".to_owned(),
            check: "true".to_owned(),
            after: vec![],
        }])
    );
}

#[test]
fn source_lines_include_leading_blank_lines_and_intercepted_tier_directives() {
    let task = TaskList::parse(
        "\nBrief.\n\n1. Feature\n[ ] 1.1 Item\n\nTier: normal\n    Worker steps:\n      - W1 First\n        Files: a\n        Check: reviewer\n",
    )
    .unwrap();
    assert_eq!(
        task.worker_steps("1.1".parse().unwrap()),
        Err(WorkerStepsError {
            line: NonZeroUsize::new(11).unwrap(),
            problem: WorkerStepsProblem::ReviewerCheck,
        })
    );
}

#[test]
fn trailing_blank_lines_do_not_change_task_list_equality() {
    let body = "    Worker steps:\n    - W1 First\n      Files: a\n      Check: true\n";
    assert_eq!(list(body), list(&format!("{body}\n\n")));
}

#[test]
fn accepts_maximum_step_number_tabs_and_multiple_dependencies() {
    let task = list(
        "\tWorker steps:\n\t- W1 First\n\t\tFiles: a\n\t\tCheck: true\n\t- W2 Second\n\t\tFiles: b\n\t\tCheck: true\n\t- W65535 Last\n\t\tFiles: a, b\n\t\tCheck: exists a\n\t\tAfter: W1, W2\n",
    );
    let steps = task.worker_steps("1.1".parse().unwrap()).unwrap();
    assert_eq!(steps.len(), 3);
    assert_eq!(steps.last().unwrap().number, number(u16::MAX));
    assert_eq!(steps.last().unwrap().after, vec![number(1), number(2)]);
}

#[test]
fn refuses_zero_overflow_leading_zero_and_signed_step_numbers() {
    for token in ["W0", "W65536", "W01", "W+1", "W-1", "W", "1"] {
        let task = list(&format!(
            "    Worker steps:\n    - {token} First\n      Files: a\n      Check: true\n"
        ));
        assert_eq!(
            task.worker_steps("1.1".parse().unwrap()),
            Err(WorkerStepsError {
                line: NonZeroUsize::new(6).unwrap(),
                problem: WorkerStepsProblem::NotNumbered,
            }),
            "{token}",
        );
    }
}

/// The item labels have the same meaning with either supported worker-step indentation.
fn assert_block_ends_at_item_label(label: &str) {
    for indent in ["    ", "      "] {
        let task = list(&format!(
            "    Worker steps:\n{indent}- W1 First\n{indent}  Files: a\n{indent}  Check: true\n    {label}\n    - accepted\n"
        ));
        assert_eq!(
            task.worker_steps("1.1".parse().unwrap()),
            Ok(vec![WorkerStepSpec {
                number: number(1),
                title: "First".to_owned(),
                files: "a".to_owned(),
                check: "true".to_owned(),
                after: vec![],
            }]),
            "label {label:?}, step indentation {indent:?}"
        );
    }
}

#[test]
fn expected_result_label_ends_worker_blocks_in_both_indentation_layouts() {
    assert_block_ends_at_item_label("Expected result:");
}

#[test]
fn checks_label_ends_worker_blocks_in_both_indentation_layouts() {
    assert_block_ends_at_item_label("Checks:");
}

#[test]
fn share_label_ends_worker_blocks_in_both_indentation_layouts() {
    assert_block_ends_at_item_label("Share: a short note");
}

#[test]
fn unrecognized_and_nested_item_labels_remain_worker_block_faults() {
    for (tail, problem) in [
        ("    Notes: prose", WorkerStepsProblem::NotNumbered),
        ("    Expected result: inline", WorkerStepsProblem::NotNumbered),
        ("      Checks:", WorkerStepsProblem::UnknownLine),
    ] {
        let task = list(&format!(
            "    Worker steps:\n    - W1 First\n      Files: a\n      Check: true\n{tail}\n    - accepted\n"
        ));
        assert_eq!(
            task.worker_steps("1.1".parse().unwrap()),
            Err(WorkerStepsError {
                line: NonZeroUsize::new(9).unwrap(),
                problem,
            }),
            "{tail}"
        );
    }
}
