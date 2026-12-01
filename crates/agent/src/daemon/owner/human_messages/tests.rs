//! Tests of the cut of a message to the length a notification carries.

use super::{MAX_TEXT_CHARS, cut};

#[test]
fn a_short_text_is_kept_whole() {
    assert_eq!(cut("Which branch?"), "Which branch?");
}

#[test]
fn a_text_of_the_most_characters_is_kept_whole() {
    let text = "é".repeat(MAX_TEXT_CHARS);

    assert_eq!(cut(&text), text);
}

#[test]
fn a_longer_text_is_cut_to_the_most_characters_and_ends_with_an_ellipsis() {
    let text = "é".repeat(MAX_TEXT_CHARS + 1);

    let cut = cut(&text);

    assert_eq!(cut.chars().count(), MAX_TEXT_CHARS);
    assert_eq!(cut, format!("{}…", "é".repeat(MAX_TEXT_CHARS - 1)));
}
