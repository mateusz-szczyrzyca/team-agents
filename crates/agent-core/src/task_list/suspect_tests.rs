//! Suspect item lines: a heading or a bullet that holds an item line is not an item, and `agent run` refuses it.

use super::*;

fn suspects(text: &str) -> Vec<(usize, String)> {
    suspect_item_lines(text)
        .into_iter()
        .map(|suspect| (suspect.line, suspect.text))
        .collect()
}

#[test]
fn suspect_item_lines_table() {
    let suspect = |line: &str| vec![(1, line.to_owned())];
    let cases: [(&str, Vec<(usize, String)>); 13] = [
        ("## [ ] 1.1 A", suspect("## [ ] 1.1 A")),
        ("### [x] 2.3 B", suspect("### [x] 2.3 B")),
        ("- [ ] 1.1 A", suspect("- [ ] 1.1 A")),
        ("* [ ] 1.1 A", suspect("* [ ] 1.1 A")),
        ("## - [ ] 1.1 A", suspect("## - [ ] 1.1 A")),
        ("[ ] 1.1 A", vec![]),
        ("    ## [ ] 1.1 A", vec![]),
        ("## Done when", vec![]),
        ("- [ ] tidy up", vec![]),
        ("## [ ] 1 A", vec![]),
        ("##[X] 1.1 Ä", suspect("##[X] 1.1 Ä")),
        ("-   [ ] 1.1 A", suspect("-   [ ] 1.1 A")),
        ("", vec![]),
    ];
    for (text, expected) in cases {
        assert_eq!(suspects(text), expected, "{text:?}");
    }
}

#[test]
fn two_suspect_lines_are_both_given_in_order_with_their_numbers() {
    let text = "Brief.\n\n1. Feature\n## [ ] 1.1 A\n    body\n- [x] 1.2 B\n[ ] 1.3 C\n";

    assert_eq!(
        suspect_item_lines(text),
        [
            SuspectLine {
                line: 4,
                text: "## [ ] 1.1 A".to_owned()
            },
            SuspectLine {
                line: 6,
                text: "- [x] 1.2 B".to_owned()
            },
        ]
    );
}

#[test]
fn a_list_with_a_suspect_line_in_its_brief_still_parses() {
    let list = TaskList::parse("Brief.\n## [ ] 1.1 A\n\n1. Feature\n[ ] 1.2 B\n").expect("a valid list");

    assert_eq!(list.items().count(), 1);
}
