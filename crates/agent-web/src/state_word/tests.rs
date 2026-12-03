//! Unit tests for [`state_word`].

use crate::html::Html;

use super::state_word;

#[test]
fn state_word_wraps_the_word_with_class_and_data_attribute() {
    let mut html = Html::new();
    state_word(&mut html, "running");
    assert_eq!(
        html.finish().as_str(),
        "<span class=\"state\" data-state-word=\"running\">running</span>"
    );
}

#[test]
fn state_word_escapes_html_characters_in_both_attribute_and_text() {
    let mut html = Html::new();
    state_word(&mut html, "<a&\"'b>");
    assert_eq!(
        html.finish().as_str(),
        "<span class=\"state\" data-state-word=\"&lt;a&amp;&quot;&#39;b&gt;\">&lt;a&amp;&quot;&#39;b&gt;</span>"
    );
}

#[test]
fn state_word_preserves_non_ascii_text() {
    let mut html = Html::new();
    state_word(&mut html, "日本語");
    assert_eq!(
        html.finish().as_str(),
        "<span class=\"state\" data-state-word=\"日本語\">日本語</span>"
    );
}
