//! The `## Acceptance` section of a task list: its lines become the team's `before_task_closes` checks.

use super::*;
use crate::config::OnFail;

fn id(text: &str) -> ItemId {
    text.parse().expect("a valid item ID")
}

fn parsed(text: &str) -> TaskList {
    TaskList::parse(text).expect("a valid list")
}

fn failure(text: &str) -> TaskListError {
    TaskList::parse(text).expect_err("an invalid list")
}

fn line(n: usize) -> NonZeroUsize {
    NonZeroUsize::new(n).expect("a positive line number")
}

/// A small task list with an acceptance section whose checks are `lines`.
fn with_acceptance(lines: &str) -> String {
    format!("Build the thing.\n\n1. Feature\n[ ] 1.1 Item\n    Do it.\n\n## Acceptance\n{lines}")
}

#[test]
fn an_acceptance_section_after_the_items_gives_its_checks_in_order() {
    let list =
        TaskList::parse(&with_acceptance("\n- build: make build\n\n- site: sh tools/site.sh\n")).expect("a valid list");
    let checks = list.acceptance();
    assert_eq!(checks.len(), 2);
    assert_eq!(checks[0].name().as_str(), "build");
    assert_eq!(checks[0].run().program().as_path().to_str(), Some("sh"));
    assert_eq!(
        checks[0].run().args().as_slice(),
        ["-c".to_owned(), "make build".to_owned()]
    );
    assert_eq!(checks[0].timeout().whole_minutes(), 10);
    assert_eq!(checks[0].on_fail(), OnFail::AskHuman);
    assert_eq!(checks[1].name().as_str(), "site");
    assert_eq!(
        checks[1].run().args().as_slice(),
        ["-c".to_owned(), "sh tools/site.sh".to_owned()]
    );
    assert_eq!(
        list.item(id("1.1")).map(|item| item.description.as_str()),
        Some("Do it.")
    );
}

#[test]
fn a_line_that_is_not_a_check_in_the_section_is_refused_naming_it() {
    for bad in [
        "foo",
        "1. More",
        "[ ] 2.1 x",
        "## Notes",
        "## Acceptance",
        "2. Another feature",
    ] {
        let text = with_acceptance(&format!("- good: true\n{bad}\n"));
        let err = failure(&text);
        assert!(
            matches!(&err, TaskListError::AcceptanceLine { line: at_line } if *at_line == line(9)),
            "{bad:?}: {err:?}"
        );
    }
}

#[test]
fn an_invalid_acceptance_check_is_refused_naming_its_line() {
    for (bad, at) in [
        ("- Build: make", 8),
        ("- -bad: make", 8),
        ("- no-colon", 8),
        ("- ok:", 8),
    ] {
        let text = with_acceptance(&format!("{bad}\n"));
        let err = failure(&text);
        assert!(
            matches!(&err, TaskListError::InvalidAcceptanceCheck { line: at_line, .. } if *at_line == line(at)),
            "{bad:?}: {err:?}"
        );
    }
}

#[test]
fn acceptance_before_the_first_feature_stays_brief_text() {
    let text = "Brief.\n\n## Acceptance\n- build: make build\n\n1. Feature\n[ ] 1.1 Item\n";
    let list = parsed(text);
    assert_eq!(list.brief(), "Brief.\n\n## Acceptance\n- build: make build");
    assert!(list.acceptance().is_empty());
}

#[test]
fn a_stored_task_list_without_the_section_parses_as_before() {
    let list =
        TaskList::parse(include_str!("../../tests/fixtures/rust-agent-plan.md")).expect("the fixture of today parses");
    assert!(list.acceptance().is_empty());
    assert!(!list.features().is_empty());
}
