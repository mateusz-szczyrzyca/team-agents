//! Unit tests for `Produces:` lines and [`check_like_run`].

use std::num::NonZeroUsize;

use super::*;
use crate::state::TaskListText;

fn item_id(text: &str) -> ItemId {
    text.parse().expect("a valid item ID")
}

fn line_no(n: usize) -> NonZeroUsize {
    NonZeroUsize::new(n).expect("non-zero line number")
}

#[test]
fn an_item_names_the_task_list_it_produces() {
    let text = "1. Research\n\
                [ ] 1.1 Research the flaky merge queue\n\
                Tier: investigator\n\
                \x20   Produces: task-list tasks/merge-queue.md\n\
                \x20   Write the follow-up task list.\n\
                [ ] 1.2 Plain item\n\
                \x20   No produced list.\n";
    let list = TaskList::parse(text).expect("valid task list");

    let produced = list
        .produced(item_id("1.1"))
        .expect("valid Produces: line")
        .expect("item 1.1 produces a list");
    assert_eq!(produced.as_str(), "tasks/merge-queue.md");
    assert_eq!(produced.path().as_str(), "tasks/merge-queue.md");
    assert_eq!(list.produced(item_id("1.2")), Ok(None));
    assert_eq!(list.produced(item_id("9.9")), Ok(None));
}

#[test]
fn a_second_produces_line_is_refused_with_its_line() {
    let text = "1. Research\n\
                [ ] 1.1 Research\n\
                \x20   Produces: task-list tasks/first.md\n\
                \x20   Some details.\n\
                \x20   Produces: task-list tasks/second.md\n";
    let list = TaskList::parse(text).expect("lenient parse");

    let err = list.produced(item_id("1.1")).expect_err("second Produces: refused");
    assert_eq!(
        err,
        ProducedError::Duplicate {
            line: line_no(5),
            first_line: line_no(3),
        }
    );
    assert_eq!(err.line(), line_no(5));
}

#[test]
fn a_produced_path_outside_the_rules_is_refused() {
    type ErrorCheck = fn(&ProducedError) -> bool;

    let too_long = format!("{}.md", "a".repeat(MAX_PRODUCED_PATH_BYTES - 2));
    let exact_max = format!("{}.md", "a".repeat(MAX_PRODUCED_PATH_BYTES - 3));

    let valid = TaskList::parse(&format!("1. F\n[ ] 1.1 T\n    Produces: task-list {exact_max}\n")).expect("valid");
    assert_eq!(
        valid
            .produced(item_id("1.1"))
            .expect("256-byte path is accepted")
            .map(|p| p.as_str().to_owned()),
        Some(exact_max)
    );

    let cases: [(&str, ErrorCheck); 15] = [
        (
            "    Produces:",
            |e| matches!(e, ProducedError::Syntax { line } if line.get() == 3),
        ),
        (
            "    Produces: task-list",
            |e| matches!(e, ProducedError::Syntax { line } if line.get() == 3),
        ),
        (
            "    Produces: task-list tasks/a.md extra",
            |e| matches!(e, ProducedError::Syntax { line } if line.get() == 3),
        ),
        (
            "    Produces: report tasks/a.md",
            |e| matches!(e, ProducedError::UnknownKind { line, kind } if line.get() == 3 && kind == "report"),
        ),
        (
            "    Produces: task-list /abs/tasks.md",
            |e| matches!(e, ProducedError::InvalidPath { line, .. } if line.get() == 3),
        ),
        (
            "    Produces: task-list ../outside.md",
            |e| matches!(e, ProducedError::InvalidPath { line, .. } if line.get() == 3),
        ),
        (
            "    Produces: task-list tasks/../outside.md",
            |e| matches!(e, ProducedError::InvalidPath { line, .. } if line.get() == 3),
        ),
        (
            "    Produces: task-list ./tasks.md",
            |e| matches!(e, ProducedError::InvalidPath { line, .. } if line.get() == 3),
        ),
        (
            "    Produces: task-list tasks//a.md",
            |e| matches!(e, ProducedError::InvalidPath { line, .. } if line.get() == 3),
        ),
        (
            "    Produces: task-list tasks/plan.txt",
            |e| matches!(e, ProducedError::NotMarkdown { line, .. } if line.get() == 3),
        ),
        (
            "    Produces: task-list .md",
            |e| matches!(e, ProducedError::NotMarkdown { line, .. } if line.get() == 3),
        ),
        (
            "    Produces: task-list AGENTS.md",
            |e| matches!(e, ProducedError::ProtectedPath { line, .. } if line.get() == 3),
        ),
        (
            "    Produces: task-list sub/CLAUDE.md",
            |e| matches!(e, ProducedError::ProtectedPath { line, .. } if line.get() == 3),
        ),
        (
            "    Produces: task-list .github/tasks.md",
            |e| matches!(e, ProducedError::ProtectedPath { line, .. } if line.get() == 3),
        ),
        (
            "    Produces: task-list .github/workflows/ci.md",
            |e| matches!(e, ProducedError::ProtectedPath { line, .. } if line.get() == 3),
        ),
    ];

    for (directive, check) in cases {
        let list = TaskList::parse(&format!("1. F\n[ ] 1.1 T\n{directive}\n")).expect("lenient parse");
        let err = list.produced(item_id("1.1")).expect_err(directive);
        assert!(check(&err), "{directive}: unexpected error {err:?}");
    }

    let long_list =
        TaskList::parse(&format!("1. F\n[ ] 1.1 T\n    Produces: task-list {too_long}\n")).expect("lenient");
    let err = long_list.produced(item_id("1.1")).expect_err("257-byte path refused");
    assert_eq!(
        err,
        ProducedError::PathTooLong {
            line: line_no(3),
            len: MAX_PRODUCED_PATH_BYTES + 1,
            max: MAX_PRODUCED_PATH_BYTES,
        }
    );
}

#[test]
fn a_stored_list_with_a_bad_produces_line_still_loads() {
    let raw = "1. F\n[ ] 1.1 T\n    Produces: task-list ../escape.md\n";
    let json = serde_json::to_string(raw).expect("json string");
    let loaded: TaskListText = serde_json::from_str(&json).expect("stored list still loads");

    let err = loaded
        .list()
        .produced(item_id("1.1"))
        .expect_err("bad Produces: is caught on demand");
    assert!(
        matches!(err, ProducedError::InvalidPath { line, .. } if line.get() == 3),
        "unexpected error: {err:?}"
    );
}

#[test]
fn check_like_run_checks_parse_suspect_worker_steps_and_produces() {
    let ok_text = "1. Research\n[ ] 1.1 Investigate\n    Produces: task-list tasks/next.md\n";
    let list = check_like_run(ok_text).expect("valid list passes");
    assert_eq!(list.features().len(), 1);
    assert_eq!(list.items().count(), 1);

    let parse_err = check_like_run("   \n").expect_err("empty list refused");
    assert!(matches!(parse_err, ListCheckError::Parse(TaskListError::Empty)));

    let suspect_err = check_like_run("Brief.\n\n## [ ] 1.1 Heading item\n").expect_err("suspect line refused");
    assert!(matches!(suspect_err, ListCheckError::SuspectItems(lines) if !lines.is_empty()));

    let worker_err =
        check_like_run("1. F\n[ ] 1.1 T\n    Worker steps:\n    - W1\n").expect_err("bad worker step refused");
    assert!(matches!(worker_err, ListCheckError::WorkerSteps(_)));

    let produced_err =
        check_like_run("1. F\n[ ] 1.1 T\n    Produces: task-list AGENTS.md\n").expect_err("bad produces refused");
    assert!(matches!(
        produced_err,
        ListCheckError::Produced(ProducedError::ProtectedPath { line, .. }) if line.get() == 3
    ));
}
