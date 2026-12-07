//! Review regressions for worker-block boundaries and validation branches.

use super::*;

fn parse(body: &str) -> Result<Vec<WorkerStepSpec>, WorkerStepsError> {
    TaskList::parse(&format!("Brief.\n\n1. Feature\n[ ] 1.1 Item\n{body}"))
        .unwrap()
        .worker_steps("1.1".parse().unwrap())
}

#[test]
fn empty_blocks_are_rejected_at_the_header_before_labels_and_at_end_of_item() {
    for suffix in [
        "",
        "    Expected result:\n    - done\n",
        "    Checks:\n    - done\n",
        "    Share: notes\n",
    ] {
        assert_eq!(
            parse(&format!("    Worker steps:\n{suffix}")),
            Err(WorkerStepsError {
                line: NonZeroUsize::new(5).unwrap(),
                problem: WorkerStepsProblem::NotNumbered,
            }),
            "{suffix}"
        );
    }
}

#[test]
fn examples_in_labeled_parts_or_nested_prose_are_not_worker_blocks() {
    for prefix in [
        "    Expected result:\n    - Example:\n",
        "    Checks:\n    - Example:\n",
        "    - Example:\n",
    ] {
        assert_eq!(
            parse(&format!(
                "{prefix}      Worker steps:\n      - W1 Bad\n        Files: a\n"
            )),
            Ok(vec![]),
            "{prefix}"
        );
    }
    for label in ["Expected result:", "Checks:"] {
        assert_eq!(
            parse(&format!(
                "    {label}\n    Worker steps:\n    - W1 Bad\n      Files: a\n"
            )),
            Ok(vec![]),
            "{label}"
        );
    }
}

#[test]
fn a_step_cannot_be_less_indented_than_its_header() {
    assert_eq!(
        parse("    Worker steps:\n  - W1 Bad\n    Files: a\n    Check: true\n"),
        Err(WorkerStepsError {
            line: NonZeroUsize::new(6).unwrap(),
            problem: WorkerStepsProblem::NotNumbered,
        })
    );
}

#[test]
fn invalid_fields_and_dependencies_report_their_physical_lines() {
    use WorkerStepsProblem::{AfterLater, NoCheck, NoFiles, UnknownLine};
    let one = NonZeroU16::new(1).unwrap();
    let two = NonZeroU16::new(2).unwrap();
    let cases = [
        ("    - W1 First\n      Files:   \n      Check: true", 7, NoFiles),
        ("    - W1 First\n      Files: a\n      Check:   ", 8, NoCheck),
        (
            "    - W1 First\n      Files: a\n      Files: b\n      Check: true",
            8,
            UnknownLine,
        ),
        (
            "    - W1 First\n      Files: a\n      Check: true\n      Check: false",
            9,
            UnknownLine,
        ),
        (
            "    - W1 First\n      Files: a\n      Check: true\n      After: W1\n      After: W2",
            10,
            UnknownLine,
        ),
        (
            "    - W1 First\n      Files: a\n      Check: true\n      After:",
            9,
            UnknownLine,
        ),
        (
            "    - W1 First\n      Files: a\n      Check: true\n      After: Wbad",
            9,
            UnknownLine,
        ),
        (
            "    - W1 First\n      Files: a\n      Check: true\n      After: W1,",
            9,
            UnknownLine,
        ),
        (
            "    - W1 First\n      Files: a\n      Check: true\n      After: W1",
            9,
            AfterLater(one),
        ),
        (
            "    - W2 First\n      Files: a\n      Check: true\n      After: W1\n    - W1 Second\n      Files: b\n      Check: true",
            9,
            AfterLater(one),
        ),
        (
            "    - W2 First\n      Files: a\n      Check: true\n    - W1 Second\n      Files: b\n      Check: true\n      After: W2",
            12,
            AfterLater(two),
        ),
        (
            "    - W1 First\n      Check: true\n    - W2 Second\n      Files: b\n      Check: true",
            6,
            NoFiles,
        ),
        (
            "    - W1 First\n      Files: a\n    - W2 Second\n      Files: b\n      Check: true",
            6,
            NoCheck,
        ),
        (
            "    - W1 First\n      Files: a\n      Check: true\n    Share: notes\n    Worker steps:\n    - W2 Second\n      Files: b\n      Check: true",
            10,
            UnknownLine,
        ),
    ];
    for (body, line, problem) in cases {
        assert_eq!(
            parse(&format!("    Worker steps:\n{body}\n")),
            Err(WorkerStepsError {
                line: NonZeroUsize::new(line).unwrap(),
                problem,
            }),
            "{body}"
        );
    }
}

#[test]
fn examples_after_a_real_block_do_not_add_worker_steps() {
    let body = "    Worker steps:\n    - W1 Real\n      Files: a\n      Check: true\n";
    for suffix in [
        "    Expected result:\n    Worker steps:\n    - W2 Example\n      Files: b\n",
        "    Checks:\n    Worker steps:\n    - W2 Example\n      Files: b\n",
        "    Share: notes\n      Worker steps:\n      - W2 Example\n        Files: b\n",
    ] {
        assert_eq!(parse(&format!("{body}{suffix}")), parse(body), "{suffix}");
    }
}
