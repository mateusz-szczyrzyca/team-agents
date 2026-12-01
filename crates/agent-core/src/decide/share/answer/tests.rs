use super::*;

/// The id `text` names, for the expected lists of the table.
fn share_id(text: &str) -> ShareId {
    text.parse().unwrap()
}

// Rule: the shares a member names as answered are its `SHARE: <id>` lines; every other line names none.
#[test]
fn answered_shares_table() {
    let cases: [(&str, Option<&str>, Vec<ShareId>); 7] = [
        ("no message", None, vec![]),
        ("no line", Some("Finished the work.\nSTATUS: DONE"), vec![]),
        (
            "one line",
            Some("Done.\nSHARE: 1.1#1\nSTATUS: DONE"),
            vec![share_id("1.1#1")],
        ),
        (
            "two lines, in order",
            Some("SHARE: 1.1#2\nSHARE: 1.1#1\nSTATUS: DONE"),
            vec![share_id("1.1#2"), share_id("1.1#1")],
        ),
        ("none", Some("SHARE: none\nSTATUS: DONE"), vec![]),
        ("an id without a number", Some("SHARE: 1.1\nSTATUS: DONE"), vec![]),
        (
            "an indented line",
            Some("  \tSHARE: 2.1#3  \nSTATUS: DONE"),
            vec![share_id("2.1#3")],
        ),
    ];
    for (name, message, expected) in cases {
        assert_eq!(answered_shares(message), expected, "{name}");
    }
}
