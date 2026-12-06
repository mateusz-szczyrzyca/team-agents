use super::*;
use crate::ids::ItemId;

/// A helper to parse an `ItemId` from a string like "1.1".
fn id(s: &str) -> ItemId {
    s.parse().expect("valid item id in test")
}

/// A helper to parse multiple IDs.
fn ids(slice: &[&str]) -> Vec<ItemId> {
    slice.iter().map(|s| id(s)).collect()
}

#[test]
fn pr_600_form_extracts_named_items_from_what_and_why_section() {
    let text = "\
## What and why

- Item 1.1: Fix the bug.
- Item 2.1: Add the feature.

## Out of scope

None.\
";
    let valid = ids(&["1.1", "2.1", "2.2", "3.1"]);
    let found = items_named_in_description(text, &valid);
    assert_eq!(found, ids(&["1.1", "2.1"]));
}

#[test]
fn items_under_out_of_scope_heading_are_ignored() {
    let text = "\
## What and why

- Item 1.1: The main fix.

## Out of scope

- Item 2.2: Not done here.\
";
    let valid = ids(&["1.1", "2.2"]);
    let found = items_named_in_description(text, &valid);
    assert_eq!(found, ids(&["1.1"]));
}

#[test]
fn item_line_without_dash_prefix_is_ignored() {
    let text = "\
## What and why

Item 3.1: No dash here.
- Item 1.1: Has a dash.\
";
    let valid = ids(&["1.1", "3.1"]);
    let found = items_named_in_description(text, &valid);
    assert_eq!(found, ids(&["1.1"]));
}

#[test]
fn item_line_in_another_section_is_not_taken() {
    let text = "\
## What and why

- Item 1.1: The fix.

## Tests

- Item 3.1: Inside tests section — ignored.\
";
    let valid = ids(&["1.1", "3.1"]);
    let found = items_named_in_description(text, &valid);
    assert_eq!(found, ids(&["1.1"]));
}

#[test]
fn ids_not_in_valid_set_are_ignored() {
    let text = "\
## What and why

- Item 1.1: Done.
- Item 5.9: Not a team item.\
";
    let valid = ids(&["1.1", "2.1"]);
    let found = items_named_in_description(text, &valid);
    assert_eq!(found, ids(&["1.1"]));
}

#[test]
fn empty_text_returns_empty() {
    let valid = ids(&["1.1", "2.1"]);
    let found = items_named_in_description("", &valid);
    assert_eq!(found, []);
}

#[test]
fn no_what_and_why_section_returns_empty() {
    let text = "\
## Out of scope

- Item 1.1: Mentioned here only.\
";
    let valid = ids(&["1.1"]);
    let found = items_named_in_description(text, &valid);
    assert_eq!(found, []);
}

#[test]
fn what_and_why_with_no_items_returns_empty() {
    let text = "\
## What and why

Just some explanation.

## Out of scope

None.\
";
    let valid = ids(&["1.1", "2.1"]);
    let found = items_named_in_description(text, &valid);
    assert_eq!(found, []);
}

#[test]
fn preserves_order_from_the_text() {
    let text = "\
## What and why

- Item 3.1: Third.
- Item 1.1: First.
- Item 2.2: Second.\
";
    let valid = ids(&["1.1", "2.2", "3.1"]);
    let found = items_named_in_description(text, &valid);
    assert_eq!(found, ids(&["3.1", "1.1", "2.2"]));
}

#[test]
fn stops_at_next_heading_at_same_or_higher_level() {
    let text = "\
## What and why

- Item 1.1: In scope.

### Subsection

- Item 2.1: Also in scope (under subheading).

## Next section

- Item 3.1: Out of scope.\
";
    let valid = ids(&["1.1", "2.1", "3.1"]);
    let found = items_named_in_description(text, &valid);
    // `## Next section` at level 2 ends the `## What and why` scope.
    // The `### Subsection` is at level 3, deeper than What and why (level 2), so it's still inside.
    assert_eq!(found, ids(&["1.1", "2.1"]));
}

#[test]
fn a_what_and_why_heading_below_level_two_does_not_open_the_section() {
    let text = "## Out of scope\n### What and why\n- Item 2.1: Not delivered\n";
    assert_eq!(items_named_in_description(text, &ids(&["2.1"])), Vec::<ItemId>::new());
}

#[test]
fn a_what_and_why_heading_above_level_two_does_not_open_the_section() {
    let text = "# What and why\n- Item 2.1: Not delivered\n";
    assert_eq!(items_named_in_description(text, &ids(&["2.1"])), Vec::<ItemId>::new());
}
