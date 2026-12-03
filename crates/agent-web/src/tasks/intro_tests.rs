use super::intro;

#[test]
fn intro_stops_before_the_first_heading() {
    let brief = "Implementation task.\n\nBaseline: main.\n\n## Facts\n- a\n";
    assert_eq!(intro(brief).trim_end(), "Implementation task.\n\nBaseline: main.");
}

#[test]
fn intro_ignores_a_heading_inside_a_fenced_block() {
    let brief = "Start.\n\n```\n## X\n```\n\nMore.\n\n## Y\nrest\n";
    assert_eq!(intro(brief).trim_end(), "Start.\n\n```\n## X\n```\n\nMore.");
}

#[test]
fn intro_is_the_whole_brief_when_it_has_no_heading() {
    let brief = "Only text.\n\nAnd more text.\n";
    assert_eq!(intro(brief), brief);
}

#[test]
fn intro_of_a_brief_that_starts_with_a_heading_is_empty() {
    assert_eq!(intro("# Title\ntext\n"), "");
}

#[test]
fn intro_treats_any_heading_level_as_the_end() {
    assert_eq!(intro("a\n#### deep\nb\n").trim_end(), "a");
}

#[test]
fn intro_keeps_text_after_a_fence_that_closes_and_ends_at_the_next_heading() {
    let brief = "```\n# in\n```\nafter\n# out\n";
    assert_eq!(intro(brief).trim_end(), "```\n# in\n```\nafter");
}

#[test]
fn intro_keeps_non_ascii_text_whole() {
    let brief = "Zażółć gęślą jaźń.\n\n## Nagłówek\n";
    assert_eq!(intro(brief).trim_end(), "Zażółć gęślą jaźń.");
}
