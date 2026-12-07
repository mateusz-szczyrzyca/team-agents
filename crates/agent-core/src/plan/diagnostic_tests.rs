//! Correction diagnostics quote the refused line and explain existing parser rules.

use super::*;
use crate::repo_path::{PathRule, RepoPath};

#[test]
fn diagnostic_quotes_each_refused_plan_line_and_its_rule() {
    let cases = [
        ("0. Stage\n", "0. Stage", "invalid stage number"),
        ("1. \n", "1. ", "the stage has no title"),
        ("1. A\n1. B\n", "1. B", "already defined on line 1"),
        ("1. A\n[?] 1.1 B\n", "[?] 1.1 B", "it must start with"),
        ("[ ] 1.1 A\n", "[ ] 1.1 A", "the step is not in a stage"),
        ("1. A\n[ ] 2.1 B\n", "[ ] 2.1 B", "step 2.1 is under stage 1"),
        ("1. A\n[ ] 1.1 B\n[ ] 1.1 C\n", "[ ] 1.1 C", "already defined on line 2"),
        ("1. A\n[>] 1.1 B\n[>] 1.2 C\n", "[>] 1.2 C", "already is"),
        ("1. A\n    Café\n", "    Café", "indented text outside a step"),
        ("1. A\nCafé\n", "Café", "indent it under its step"),
        ("1. A\n[-] 1.1 B\n", "[-] 1.1 B", "does not say why"),
        (
            "1. A\n[ ] 1.1 B\n    Files: /x\n",
            "    Files: /x",
            "relative to the root",
        ),
        (
            "1. A\n[ ] 1.1 B\n    Check: reviewer\n    Check: reviewer\n",
            "    Check: reviewer",
            "Check: twice",
        ),
        ("1. A\n[ ] 1.1 B\n    Check:\n", "    Check:", "has no check"),
        (
            "1. A\n[ ] 1.1 B\n    Check: exists\n",
            "    Check: exists",
            "names no path",
        ),
        ("1. A\n[ ] 1.1 B\n    For:\n", "    For:", "names no requirement"),
        ("1. A\n[ ] 1.1 B\n    For: X1\n", "    For: X1", "X1"),
        ("1. A\n[ ] 1.1 B\n    After:\n", "    After:", "names no step"),
        ("1. A\n[ ] 1.1 B\n    After: oops\n", "    After: oops", "oops"),
        (
            "1. A\n[ ] 1.1 B\n    After: 1.2\n",
            "    After: 1.2",
            "missing step 1.2",
        ),
        (
            "1. A\n[ ] 1.1 B\n    After: 1.1\n",
            "    After: 1.1",
            "cannot follow itself",
        ),
        (
            "1. A\n[ ] 1.1 B\n    Check: exists /x\n",
            "    Check: exists /x",
            "relative to the root",
        ),
    ];
    for (text, line, rule) in cases {
        let error = parse_plan(text).unwrap_err();
        let diagnostic = error.diagnostic(text);
        assert!(diagnostic.contains(&format!("the line reads {line:?}")), "{diagnostic}");
        assert!(diagnostic.contains(rule), "{diagnostic}");
        assert!(diagnostic.starts_with(&error.to_string()), "{diagnostic}");
    }
}

#[test]
fn diagnostic_names_each_existing_path_rule_in_files_and_exists_checks() {
    let long = "x".repeat(4097);
    for (value, rule) in [
        ("", PathRule::Empty),
        (long.as_str(), PathRule::TooLong { max: 4096 }),
        ("/x", PathRule::Absolute),
        ("a//b", PathRule::EmptySegment),
        ("../x", PathRule::DotSegment),
        ("a\0b", PathRule::Control('\0')),
        ("docs/", PathRule::EmptySegment),
    ] {
        let problem = value.parse::<RepoPath>().unwrap_err();
        assert_eq!(problem.rule, rule);
        for error in [
            PlanError::BadFile {
                line: NonZeroUsize::MIN,
                problem: problem.clone(),
            },
            PlanError::BadCheck {
                line: NonZeroUsize::MIN,
                problem: problem.clone(),
            },
        ] {
            let diagnostic = error.diagnostic(value);
            assert!(
                diagnostic.contains(&format!("invalid repository path {value:?}: {rule}")),
                "{diagnostic}"
            );
            if value.ends_with('/') {
                assert!(diagnostic.contains("not a directory"), "{diagnostic}");
            }
        }
    }
}

#[test]
fn diagnostic_keeps_whole_text_faults_and_standalone_multiline_checks() {
    for error in [
        PlanError::Empty,
        PlanError::TooLarge { len: 20, max: 10 },
        PlanError::TooLargeWrittenBack { len: 20, max: 10 },
    ] {
        assert_eq!(error.diagnostic(""), error.to_string());
    }
    let error = "reviewer\nexists x".parse::<Check>().unwrap_err();
    assert_eq!(
        error.diagnostic("reviewer\nexists x"),
        "line 1: Check: is more than one line — the line reads \"reviewer\""
    );
}

#[test]
fn diagnostic_does_not_introduce_a_glob_rule() {
    let plan = parse_plan("1. A\n[ ] 1.1 B\n    Files: src/*.rs\n").unwrap();
    let files: Vec<_> = plan.steps().flat_map(Step::files).map(ToString::to_string).collect();
    assert_eq!(files, ["src/*.rs"]);
}
