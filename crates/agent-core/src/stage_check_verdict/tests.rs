//! The stage-check verdict parser through its public boundary.

use super::*;

#[test]
fn pass_on_the_first_line_is_a_pass() {
    let report = "PASS\nThe changelog names the version and the date.\n";

    assert_eq!(parse(report), StageCheckVerdict::Pass);
}

#[test]
fn fail_with_a_reason_is_a_fail_with_that_reason() {
    let report = "FAIL: the changelog has no entry for this version\nIt lists only older releases.\n";

    assert_eq!(
        parse(report),
        StageCheckVerdict::Fail {
            reason: "the changelog has no entry for this version".to_owned(),
        }
    );
}

#[test]
fn fail_without_a_reason_is_unclear() {
    for report in ["FAIL\n", "FAIL:\n", "FAIL:   \n"] {
        assert_eq!(parse(report), StageCheckVerdict::Unclear, "{report:?}");
    }
}

#[test]
fn lowercase_or_decorated_words_are_unclear() {
    for report in [
        "pass\nThe changelog is fine.\n",
        "Pass\n",
        "PASS.\n",
        "**PASS**\n",
        "fail: the changelog is missing\n",
        "PASS, but only partly\n",
    ] {
        assert_eq!(parse(report), StageCheckVerdict::Unclear, "{report:?}");
    }
}

#[test]
fn an_empty_report_is_unclear() {
    assert_eq!(parse(""), StageCheckVerdict::Unclear);
}

#[test]
fn leading_blank_lines_are_skipped() {
    let report = "\n   \n\nPASS\nlooks good\n";

    assert_eq!(parse(report), StageCheckVerdict::Pass);
}

#[test]
fn pass_with_surrounding_whitespace_is_a_pass() {
    let report = "  PASS\t\nlooks good\n";

    assert_eq!(parse(report), StageCheckVerdict::Pass);
}

#[test]
fn fail_with_surrounding_whitespace_is_a_fail_with_that_reason() {
    let report = "  FAIL: the changelog is missing  \nIt lists only older releases.\n";

    assert_eq!(
        parse(report),
        StageCheckVerdict::Fail {
            reason: "the changelog is missing".to_owned(),
        }
    );
}
