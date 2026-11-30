//! Share lines: an item's `Share:` lines are read as its shares, and a share ID prints and parses as `ITEM#NUMBER`.

use super::*;

fn item_id(text: &str) -> ItemId {
    text.parse().expect("a valid item ID")
}

#[test]
fn an_item_gives_its_share_lines_in_order() {
    let list = TaskList::parse("1. F\n[ ] 1.1 T\n    Do it.\n    Share: first\n    More.\n    Share: second\n")
        .expect("a valid list");
    assert_eq!(list.shares(item_id("1.1")), ["first", "second"]);
}

#[test]
fn a_share_line_inside_expected_result_is_still_a_share() {
    let list = TaskList::parse("1. F\n[ ] 1.1 T\n    Expected result:\n    - done\n    Share: check it\n")
        .expect("a valid list");
    assert_eq!(list.shares(item_id("1.1")), ["check it"]);
}

#[test]
fn an_empty_share_line_is_no_share_and_no_error() {
    let list = TaskList::parse("1. F\n[ ] 1.1 T\n    Share:   \n").expect("a valid list");
    assert_eq!(list.shares(item_id("1.1")), &[] as &[String]);
}

#[test]
fn the_description_of_an_item_with_shares_is_unchanged() {
    let without =
        TaskList::parse("1. F\n[ ] 1.1 T\n    Do it.\n    Expected result:\n    - done\n").expect("a valid list");
    let with = TaskList::parse("1. F\n[ ] 1.1 T\n    Do it.\n    Share: check it\n    Expected result:\n    - done\n")
        .expect("a valid list");
    let (plain, shared) = (
        without.item(item_id("1.1")).expect("the item"),
        with.item(item_id("1.1")).expect("the item"),
    );
    let shared_lines: Vec<&str> = shared
        .description
        .lines()
        .filter(|line| !line.contains("Share: check it"))
        .collect();
    assert_eq!(shared_lines, plain.description.lines().collect::<Vec<_>>());
    assert!(shared.description.contains("Share: check it"));
    assert_eq!(shared.expected_result, plain.expected_result);
}

#[test]
fn a_share_id_prints_and_parses_as_item_hash_number() {
    let parsed = "2.1#2".parse::<ShareId>();
    assert!(matches!(&parsed, Ok(id) if id.item() == item_id("2.1") && id.number().get() == 2));
    assert!(matches!(&parsed, Ok(id) if id.to_string() == "2.1#2"));
    assert!(matches!("2.1".parse::<ShareId>(), Err(InvalidShareId::Shape { .. })));
    assert!(matches!("2.1#0".parse::<ShareId>(), Err(InvalidShareId::Number { .. })));
    assert!(matches!("#1".parse::<ShareId>(), Err(InvalidShareId::Shape { .. })));
}

#[test]
fn a_share_id_with_a_bad_item_or_a_non_canonical_number_is_refused() {
    assert!(matches!(
        "2.1#+2".parse::<ShareId>(),
        Err(InvalidShareId::Number { .. })
    ));
    assert!(matches!(
        "2.1#02".parse::<ShareId>(),
        Err(InvalidShareId::Number { .. })
    ));
    assert!(matches!("x.1#2".parse::<ShareId>(), Err(InvalidShareId::Item { .. })));
}
