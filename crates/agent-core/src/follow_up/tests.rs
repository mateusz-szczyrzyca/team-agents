//! The follow-up task list keeps the output of the failed check out of the file's items, allowances and headers.

use super::task_list_with_output;
use crate::task_list::{TaskList, suspect_item_lines};

/// A task file with two header lines, a brief sentence, two features and their items.
const FILE: &str = "Coordinator: claude-1\nShort desc: Fix the build\nThe build must pass.\n1. Repair the build\n[ ] 1.1 Fix the first error\n2. Check the docs\n[ ] 2.1 Read the docs\n";

/// The output lines that would each become an item, a header or a section if they were not quoted.
const OUTPUT: [&str; 6] = [
    "1. Fix it",
    "[ ] 1.1 x",
    "Allow: src/**",
    "Short desc: y",
    "## Acceptance",
    "Depends on: 1",
];

#[test]
fn the_output_follows_the_header_lines_and_each_line_is_quoted() {
    let text = task_list_with_output(
        FILE,
        "Follow-up of team team-1: check build failed on abc.",
        &["error one", ""],
    );
    assert_eq!(
        text,
        "Coordinator: claude-1\nShort desc: Fix the build\nThe build must pass.\nFollow-up of team team-1: check build failed on abc.\n    > error one\n    > \n1. Repair the build\n[ ] 1.1 Fix the first error\n2. Check the docs\n[ ] 2.1 Read the docs\n"
    );
}

#[test]
fn output_lines_that_look_like_items_headers_or_sections_stay_in_the_brief() {
    let text = task_list_with_output(FILE, "Follow-up of team team-1: check build failed on abc.", &OUTPUT);
    let original = TaskList::parse(FILE).unwrap();
    let parsed = TaskList::parse(&text).unwrap();
    let titles = |list: &TaskList| list.items().map(|item| item.title.clone()).collect::<Vec<_>>();
    assert_eq!(titles(&parsed), titles(&original));
    assert_eq!(parsed.short_desc(), original.short_desc());
    assert_eq!(parsed.allowances(), original.allowances());
    assert_eq!(parsed.coordinator(), original.coordinator());
    assert_eq!(suspect_item_lines(&text).len(), 0);
    assert!(text.contains("\n    > Allow: src/**\n"));
    assert!(text.contains("\n    > ## Acceptance\n"));
}

#[test]
fn a_file_without_features_gets_the_output_at_its_end() {
    let text = task_list_with_output("Just a brief.\n", "Follow-up of team team-1.", &["done"]);
    assert_eq!(text, "Just a brief.\nFollow-up of team team-1.\n    > done\n");
}

#[test]
fn the_acceptance_checks_of_the_file_stay_the_files_acceptance_checks() {
    let file =
        "Brief.\n1. Feature\n[ ] 1.1 Item\n    Do it.\n\n## Acceptance\n- build: make build\n- smoke: make test\n";
    let original = TaskList::parse(file).unwrap();
    let text = task_list_with_output(file, "Follow-up of team team-1: check site failed on abc.", &OUTPUT);
    let parsed = TaskList::parse(&text).unwrap();
    assert_eq!(parsed.acceptance(), original.acceptance());
    assert_eq!(parsed.has_acceptance_section(), original.has_acceptance_section());
    assert_eq!(parsed.acceptance().len(), 2);
}
