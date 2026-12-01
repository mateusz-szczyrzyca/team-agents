use super::Html;

#[test]
fn text_is_escaped() {
    let mut html = Html::new();
    html.text("<a href=\"x\">&'");
    assert_eq!(html.finish(), "&lt;a href=&quot;x&quot;&gt;&amp;&#39;");
}

#[test]
fn attribute_is_escaped() {
    let mut html = Html::new();
    html.attr("<a href=\"x\">&'");
    assert_eq!(html.finish(), "&lt;a href=&quot;x&quot;&gt;&amp;&#39;");
}

#[test]
fn escaping_preserves_empty_and_unicode_text_without_double_escaping() {
    let mut html = Html::new();
    html.text("").text("Zażółć 日本語").attr(" &lt;");
    assert_eq!(html.finish(), "Zażółć 日本語 &amp;lt;");
}

#[test]
fn finished_markup_is_not_escaped_again_when_it_is_trusted() {
    let mut inner = Html::new();
    inner.raw("<b>").text("<x>").raw("</b>");
    let inner = inner.finish();
    let mut outer = Html::new();

    outer.raw("<p>").trusted(&inner).raw("</p>");

    assert_eq!(outer.finish(), "<p><b>&lt;x&gt;</b></p>");
}
