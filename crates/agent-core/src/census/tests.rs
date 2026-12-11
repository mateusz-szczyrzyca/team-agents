use super::*;

/// A list built from `(name, ignored)` pairs.
fn list(tests: &[(&str, bool)]) -> CensusList {
    CensusList::new(tests.iter().map(|(name, ignored)| ListedTest {
        name: (*name).to_owned(),
        ignored: *ignored,
    }))
}

/// The summary line of a run of `ran` tests with `skipped` skipped, in nextest's shape.
fn summary(ran: usize, skipped: usize) -> String {
    format!("     Summary [   0.004s] {ran} tests run: {ran} passed, {skipped} skipped")
}

/// One row of the counts table: what the tip lists and what the gate's output says about its run.
struct CountCase {
    name: &'static str,
    tip: CensusList,
    captured: String,
    counts: CountVerdict,
}

#[test]
fn the_census_counts_the_tests_the_tip_lists_against_the_gate_summary() {
    let two = || list(&[("tests::a", false), ("tests::b", false)]);
    let cases = vec![
        CountCase {
            name: "all ran",
            tip: two(),
            captured: summary(2, 0),
            counts: CountVerdict::Complete {
                runnable: 2,
                skipped: 0,
            },
        },
        CountCase {
            name: "one fewer",
            tip: two(),
            captured: summary(1, 0),
            counts: CountVerdict::Mismatch {
                runnable: 2,
                ran: 1,
                skipped: 0,
            },
        },
        CountCase {
            name: "a filter that ran 0",
            tip: two(),
            captured: summary(0, 2),
            counts: CountVerdict::Mismatch {
                runnable: 2,
                ran: 0,
                skipped: 2,
            },
        },
        CountCase {
            name: "no summary line",
            tip: two(),
            captured: "ok    rust              1s\n".to_owned(),
            counts: CountVerdict::NoSummary(SummaryError::Missing),
        },
        CountCase {
            name: "two summary lines",
            tip: two(),
            captured: format!("{}\n{}", summary(2, 0), summary(2, 0)),
            counts: CountVerdict::NoSummary(SummaryError::Ambiguous),
        },
        CountCase {
            name: "an ignored test",
            tip: list(&[("tests::a", false), ("tests::b", false), ("tests::c", true)]),
            captured: summary(2, 1),
            counts: CountVerdict::Complete {
                runnable: 2,
                skipped: 1,
            },
        },
    ];
    for case in cases {
        assert_eq!(
            judge(&CensusList::default(), &case.tip, &case.captured).counts,
            case.counts,
            "case: {}",
            case.name
        );
    }
}

/// One row of the removed-tests table.
struct RemovedCase {
    name: &'static str,
    base: CensusList,
    tip: CensusList,
    removed: &'static [&'static str],
}

#[test]
fn the_census_reports_the_tests_of_the_base_the_tip_lost() {
    let two = || list(&[("tests::a", false), ("tests::b", false)]);
    let cases = vec![
        RemovedCase {
            name: "nothing lost",
            base: two(),
            tip: two(),
            removed: &[],
        },
        RemovedCase {
            name: "a test removed at the tip",
            base: two(),
            tip: list(&[("tests::a", false)]),
            removed: &["tests::b"],
        },
        RemovedCase {
            name: "a test renamed",
            base: list(&[("tests::old", false)]),
            tip: list(&[("tests::new", false)]),
            removed: &["tests::old"],
        },
    ];
    for case in cases {
        let removed = case.removed.iter().map(|name| (*name).to_owned()).collect::<Vec<_>>();
        assert_eq!(removed_tests(&case.base, &case.tip), removed, "case: {}", case.name);
    }
}

#[test]
fn a_census_list_keeps_the_names_and_their_ignored_flags() {
    let json = r#"{"rust-build-meta":{"target-directory":"/x/target"},"test-count":3,
        "rust-suites":{"crate-a":{"package-name":"crate-a","testcases":{
            "tests::one":{"kind":"test","ignored":false,"filter-match":{"status":"matches"}},
            "tests::two":{"kind":"test","ignored":false,"filter-match":{"status":"matches"}},
            "tests::skip":{"kind":"test","ignored":true,"filter-match":{"status":"mismatch","reason":"ignored"}}}}}}"#;

    let parsed = CensusList::parse_nextest_list(json).expect("the probe JSON parses");

    assert_eq!(
        parsed,
        list(&[
            (r#""crate-a"::"tests::one""#, false),
            (r#""crate-a"::"tests::two""#, false),
            (r#""crate-a"::"tests::skip""#, true)
        ])
    );
    assert_eq!(
        parsed.names().collect::<Vec<_>>(),
        [
            r#""crate-a"::"tests::one""#,
            r#""crate-a"::"tests::skip""#,
            r#""crate-a"::"tests::two""#
        ]
    );
}

#[test]
fn a_census_list_merges_every_suite_of_the_list() {
    let json = r#"{"rust-suites":{"a":{"testcases":{"x":{"ignored":false}}},
        "b":{"testcases":{"y":{"ignored":true}}}}}"#;

    let parsed = CensusList::parse_nextest_list(json).expect("the JSON parses");

    assert_eq!(parsed, list(&[(r#""a"::"x""#, false), (r#""b"::"y""#, true)]));
}

#[test]
fn a_census_list_refuses_text_that_is_not_nextests_object() {
    let error = CensusList::parse_nextest_list("not json at all").expect_err("not JSON");

    assert!(matches!(error, ListParseError::Json { .. }));
}

#[test]
fn the_runnable_count_leaves_the_ignored_tests_out() {
    let listed = list(&[("tests::a", false), ("tests::b", true), ("tests::c", false)]);

    assert_eq!(listed.runnable_count(), 2);
}

#[test]
fn the_summary_counts_read_the_run_and_skipped_numbers() {
    assert_eq!(
        summary_counts("     Summary [   0.004s] 2 tests run: 2 passed, 1 skipped"),
        Ok(SummaryCounts { ran: 2, skipped: 1 })
    );
}

#[test]
fn the_summary_counts_refuse_output_without_a_nextest_line() {
    assert_eq!(
        summary_counts("FAIL  rust  1s  build/gate/rust.log\nerror: test failed"),
        Err(SummaryError::Missing)
    );
}

#[test]
fn the_summary_counts_refuse_two_nextest_lines() {
    let text = format!("{}\n{}", summary(2, 0), summary(2, 0));

    assert_eq!(summary_counts(&text), Err(SummaryError::Ambiguous));
}

#[test]
fn a_line_that_only_starts_like_a_summary_is_not_one() {
    let text = "     Summary [ only a header ]\n     Summary [   0.004s] 2 tests run: 2 passed, 0 skipped";

    assert_eq!(summary_counts(text), Ok(SummaryCounts { ran: 2, skipped: 0 }));
}

#[test]
fn the_removed_tests_are_empty_when_the_lists_agree() {
    let both = list(&[("tests::a", false), ("tests::b", true)]);

    assert_eq!(removed_tests(&both, &both), Vec::<String>::new());
}

#[test]
fn identical_test_names_in_two_binaries_count_twice() {
    let json = r#"{"rust-suites":{"a":{"testcases":{"same":{"ignored":false}}},"b":{"testcases":{"same":{"ignored":false}}}}}"#;
    let parsed = CensusList::parse_nextest_list(json).expect("valid nextest list");
    assert_eq!(parsed.runnable_count(), 2);
}

#[test]
fn removing_a_test_from_only_one_binary_is_reported() {
    let base = CensusList::parse_nextest_list(r#"{"rust-suites":{"a":{"testcases":{"same":{"ignored":false}}},"b":{"testcases":{"same":{"ignored":false}}}}}"#).expect("valid base");
    let tip = CensusList::parse_nextest_list(r#"{"rust-suites":{"b":{"testcases":{"same":{"ignored":false}}}}}"#)
        .expect("valid tip");
    assert_eq!(removed_tests(&base, &tip), vec![r#""a"::"same""#.to_owned()]);
}

#[test]
fn a_single_test_nextest_summary_counts_as_complete() {
    assert_eq!(
        judge(
            &CensusList::default(),
            &list(&[("tests::only", false)]),
            "Summary [ 0.004s] 1 test run: 1 passed, 0 skipped",
        )
        .counts,
        CountVerdict::Complete {
            runnable: 1,
            skipped: 0,
        }
    );
}

#[test]
fn a_summary_text_after_other_output_on_its_line_is_not_a_nextest_summary() {
    let text = "gate log: Summary [   0.001s] 9 tests run: 9 passed, 0 skipped\n     Summary [   0.004s] 2 tests run: 2 passed, 0 skipped";

    assert_eq!(summary_counts(text), Ok(SummaryCounts { ran: 2, skipped: 0 }));
}
