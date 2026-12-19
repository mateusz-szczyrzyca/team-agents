//! The security verdict parser through its public boundary.

use super::*;

#[test]
fn a_pass_with_no_findings_is_read() {
    let report = parse("SECURITY VERDICT: PASS\n").unwrap();

    assert_eq!(report.verdict, SecurityVerdict::Pass);
    assert_eq!(report.findings, Vec::new());
}

#[test]
fn a_bold_verdict_line_is_read() {
    let report = parse("**SECURITY VERDICT: PASS**\n").unwrap();

    assert_eq!(report.verdict, SecurityVerdict::Pass);
    assert_eq!(report.findings, Vec::new());
}

#[test]
fn a_block_with_two_findings_keeps_both_in_order() {
    let text = "SECURITY VERDICT: BLOCK\n\
                FINDING S1 [T3] crates/agent/src/x.rs:10\n\
                first problem\n\
                continues here\n\
                FINDING S2 [T7] crates/agent-core/src/y.rs:20\n\
                deuxième problème → fix\n";
    let report = parse(text).unwrap();

    assert_eq!(report.verdict, SecurityVerdict::Block);
    assert_eq!(
        report.findings,
        vec![
            SecurityFinding {
                id: "S1".into(),
                threat: "T3".into(),
                place: "crates/agent/src/x.rs:10".into(),
                text: "first problem\ncontinues here".into(),
            },
            SecurityFinding {
                id: "S2".into(),
                threat: "T7".into(),
                place: "crates/agent-core/src/y.rs:20".into(),
                text: "deuxième problème → fix".into(),
            },
        ]
    );
}

#[test]
fn ask_human_is_read() {
    let text = "SECURITY VERDICT: ASK HUMAN\nFINDING S1 [T1] crates/agent/src/x.rs:4\nmaybe\n";
    let report = parse(text).unwrap();

    assert_eq!(report.verdict, SecurityVerdict::AskHuman);
    assert_eq!(
        report.findings,
        vec![SecurityFinding {
            id: "S1".into(),
            threat: "T1".into(),
            place: "crates/agent/src/x.rs:4".into(),
            text: "maybe".into(),
        }]
    );
}

#[test]
fn a_block_without_a_finding_is_refused() {
    let problem = parse("SECURITY VERDICT: BLOCK\n").unwrap_err();

    assert_eq!(problem, SecurityReportProblem::NoFindings);
}

#[test]
fn a_missing_verdict_line_is_refused() {
    for text in [
        "",
        "\n\n",
        "just an explanation\n",
        "FINDING S1 [T1] crates/agent/src/x.rs:1\n",
    ] {
        let problem = parse(text).unwrap_err();

        assert_eq!(problem, SecurityReportProblem::Missing, "{text:?}");
    }
}

#[test]
fn another_verdict_word_is_refused() {
    let problem = parse("SECURITY VERDICT: MAYBE\n").unwrap_err();

    assert_eq!(problem, SecurityReportProblem::Unknown { word: "MAYBE".into() });
}

#[test]
fn a_verdict_line_that_is_not_the_first_is_refused() {
    let problem = parse("an introduction\nSECURITY VERDICT: PASS\n").unwrap_err();

    assert_eq!(problem, SecurityReportProblem::Missing);
}

#[test]
fn a_pass_keeps_its_findings_as_notes() {
    let text = "SECURITY VERDICT: PASS\nFINDING S1 [T2] crates/agent/src/x.rs:5\na note\n";
    let report = parse(text).unwrap();

    assert_eq!(report.verdict, SecurityVerdict::Pass);
    assert_eq!(
        report.findings,
        vec![SecurityFinding {
            id: "S1".into(),
            threat: "T2".into(),
            place: "crates/agent/src/x.rs:5".into(),
            text: "a note".into(),
        }]
    );
}
