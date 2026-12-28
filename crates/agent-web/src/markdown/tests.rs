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
    assert!(
        !markup.contains("rel=\"noopener noreferrer\"></a>"),
        "the attribute escaped the anchor: {markup}"
    );
    assert!(markup.contains("&quot;"), "the quote was not escaped: {markup}");
}
