use super::render;

#[test]
fn the_subset_is_rendered() {
    let text = "# Title\n\nA **bold** word and `code`, then a link https://example.com/x.\n\
                - one\n\
                - two\n\n\n\
                ```\na fence\n```\n";
    let markup = render(text).into_string();
    assert!(markup.contains("<h1>Title</h1>"));
    assert!(markup.contains("<strong>bold</strong>"));
    assert!(markup.contains("<code>code</code>"));
    assert!(markup.contains(r#"<a href="https://example.com/x" rel="noopener noreferrer">https://example.com/x</a>"#));
    assert!(markup.contains("<ul><li>one</li><li>two</li></ul>"));
    assert!(markup.contains("<pre><code>a fence\n</code></pre>"));
}

#[test]
fn raw_html_is_escaped() {
    // A plain line renders as a paragraph; only its escape survives.
    assert_eq!(
        render("hello <b>bold</b> & \"world\"").into_string(),
        "<p>hello &lt;b&gt;bold&lt;/b&gt; &amp; &quot;world&quot;</p>"
    );
}

#[test]
fn a_script_tag_in_a_code_block_stays_text() {
    let markup = render("```\n<script>alert(1)</script>\n```").into_string();
    assert!(markup.contains("<pre><code>&lt;script&gt;alert(1)&lt;/script&gt;\n</code></pre>"));
}

#[test]
fn a_javascript_link_is_plain_text() {
    let markup = render("see javascript:alert(1) now").into_string();
    assert!(!markup.contains("<a "), "an anchor was produced: {markup}");
    assert!(markup.contains("javascript:alert(1)"));
}

#[test]
fn an_image_is_plain_text() {
    let markup = render("![logo](https://example.com/a.png)").into_string();
    assert!(!markup.contains("<img"), "an image was produced: {markup}");
    assert!(markup.contains("![logo]("));
}

#[test]
fn an_attribute_cannot_be_injected_through_a_link() {
    let markup = render("https://example.com/\"></a>").into_string();
    assert_eq!(
        markup,
        "<p><a href=\"https://example.com/\" rel=\"noopener noreferrer\">https://example.com/</a>&quot;&gt;&lt;/a&gt;</p>"
    );
}

#[test]
fn headings_render_at_each_level_up_to_three() {
    assert_eq!(
        render("## Mid\n\n### Deep\n").into_string(),
        "<h2>Mid</h2><h3>Deep</h3>"
    );
}

#[test]
fn a_fourth_level_is_not_a_heading() {
    assert_eq!(render("#### deep\n").into_string(), "<p>#### deep</p>");
}

#[test]
fn an_http_link_is_rendered() {
    assert_eq!(
        render("go http://example.com/x").into_string(),
        "<p>go <a href=\"http://example.com/x\" rel=\"noopener noreferrer\">http://example.com/x</a></p>"
    );
}

#[test]
fn a_scheme_inside_a_word_is_not_a_link() {
    assert_eq!(
        render("xhttp://example.com/x").into_string(),
        "<p>xhttp://example.com/x</p>"
    );
}

#[test]
fn trailing_punctuation_is_not_part_of_a_link() {
    assert_eq!(
        render("see https://example.com, then go on").into_string(),
        "<p>see <a href=\"https://example.com\" rel=\"noopener noreferrer\">https://example.com</a>, then go on</p>"
    );
}

#[test]
fn bold_is_not_parsed_inside_a_code_span() {
    assert_eq!(
        render("`a**b` and **c**").into_string(),
        "<p><code>a**b</code> and <strong>c</strong></p>"
    );
}

#[test]
fn a_literal_in_a_code_span_stays_text() {
    assert_eq!(render("`**literal**`").into_string(), "<p><code>**literal**</code></p>");
}

#[test]
fn closing_delimiters_are_consumed() {
    assert_eq!(render("**one**").into_string(), "<p><strong>one</strong></p>");
    assert_eq!(
        render("a `x` and `y` b").into_string(),
        "<p>a <code>x</code> and <code>y</code> b</p>"
    );
}

#[test]
fn a_link_before_bold_is_rendered_first() {
    assert_eq!(
        render("https://example.com **bold**").into_string(),
        "<p><a href=\"https://example.com\" rel=\"noopener noreferrer\">https://example.com</a> <strong>bold</strong></p>"
    );
}

#[test]
fn a_labelled_link_is_plain_text() {
    assert_eq!(
        render("[a](https://example.com)").into_string(),
        "<p>[a](https://example.com)</p>"
    );
}

#[test]
fn a_fence_language_is_not_the_first_line_of_code() {
    assert_eq!(
        render("```rust\nlet x = 1;\n```").into_string(),
        "<pre><code>let x = 1;\n</code></pre>"
    );
}

#[test]
fn plain_text_between_list_items_closes_the_list() {
    assert_eq!(
        render("- one\nplain\n- two").into_string(),
        "<ul><li>one</li></ul><p>plain</p><ul><li>two</li></ul>"
    );
}

#[test]
fn a_numbered_list_is_rendered() {
    assert_eq!(
        render("1. one\n2. **two**").into_string(),
        "<ol><li>one</li><li><strong>two</strong></li></ol>"
    );
}

#[test]
fn a_star_bullet_is_a_list_item() {
    assert_eq!(
        render("* one\n* two").into_string(),
        "<ul><li>one</li><li>two</li></ul>"
    );
}

#[test]
fn a_number_without_a_space_stays_text() {
    assert_eq!(render("1.5 is a version").into_string(), "<p>1.5 is a version</p>");
}

#[test]
fn a_change_of_list_kind_closes_the_first_list() {
    assert_eq!(
        render("- a\n1. b\n- c").into_string(),
        "<ul><li>a</li></ul><ol><li>b</li></ol><ul><li>c</li></ul>"
    );
}

#[test]
fn a_paragraph_after_a_numbered_list_closes_it() {
    assert_eq!(render("1. a\n\nafter").into_string(), "<ol><li>a</li></ol><p>after</p>");
}
