//! The rules of the checks before a review, each as a decision: the case that raises it and the nearest ones that do not.

use super::markers::Marker;
use super::*;
use crate::repo_path::{PathPattern, PathPatterns};

fn patterns(texts: &[&str]) -> PathPatterns {
    PathPatterns::try_from(
        texts
            .iter()
            .map(|text| text.parse::<PathPattern>().unwrap())
            .collect::<Vec<_>>(),
    )
    .unwrap()
}

/// Tests under `tests/` and in `*_test.go`; code under `src/` and `bin/`; `.github/` and `AGENTS.md` judge a round.
fn rules() -> Checks {
    Checks {
        test_paths: patterns(&["tests/", "*_test.go"]),
        code_paths: patterns(&["src/", "bin/"]),
        protected_paths: patterns(&[".github/", "AGENTS.md"]),
    }
}

fn path(text: &str) -> RepoPath {
    text.parse().unwrap()
}

/// A commit ID of forty copies of `digit`.
fn id(digit: char) -> CommitId {
    digit.to_string().repeat(40).parse().unwrap()
}

fn text(added: u32, removed: u32) -> Lines {
    Lines::Text { added, removed }
}

fn file(path_text: &str, change: Change, lines: Lines) -> FileChange {
    FileChange {
        path: path(path_text),
        change,
        lines,
    }
}

fn modified(path_text: &str, added: u32, removed: u32) -> FileChange {
    file(path_text, Change::Modified, text(added, removed))
}

fn added(path_text: &str, lines: u32) -> FileChange {
    file(path_text, Change::Added, text(lines, 0))
}

/// A commit named by a digit, with parents named by digits.
fn commit(digit: char, parents: &str, subject: &str, files: Vec<FileChange>) -> CommitFacts {
    CommitFacts {
        id: id(digit),
        parents: parents.chars().map(id).collect(),
        subject: subject.to_owned(),
        body: String::new(),
        files,
        merge_files: Vec::new(),
        merge_own: None,
    }
}

fn with_body(mut commit: CommitFacts, body: &str) -> CommitFacts {
    body.clone_into(&mut commit.body);
    commit
}

fn round(files: Vec<FileChange>) -> RoundFacts {
    RoundFacts {
        files,
        ..RoundFacts::default()
    }
}

fn history(commits: Vec<CommitFacts>) -> RoundFacts {
    RoundFacts {
        commits,
        ..RoundFacts::default()
    }
}

fn line(path_text: &str, number: u32, text: &str) -> AddedLine {
    AddedLine {
        path: path(path_text),
        number,
        text: text.to_owned(),
    }
}

fn found(facts: &RoundFacts) -> Vec<Issue> {
    assess(&rules(), facts, &[])
}

/// The issues of `facts` when the head `pushed` of the round is pushed to `origin`.
fn found_pushed(facts: &RoundFacts, pushed: &CommitId) -> Vec<Issue> {
    assess_pushed(&rules(), facts, &[], &[], Some(pushed))
}

// ---- protected files ----------------------------------------------------------------------------------------------

// Rule: a protected file that changes in any way is an issue only the human may allow.
#[test]
fn a_protected_file_that_changes_is_an_issue_only_the_human_may_allow() {
    let issues = found(&round(vec![modified("AGENTS.md", 1, 0)]));

    assert_eq!(
        issues,
        [Issue::ProtectedChanged {
            path: path("AGENTS.md"),
            change: Touch::Modified
        }]
    );
    assert_eq!(issues[0].judge(), Judge::Human);
    assert_eq!(issues[0].subject(), Subject::Path(path("AGENTS.md")));
}

#[test]
fn a_protected_file_is_an_issue_whether_added_modified_deleted_or_renamed() {
    let cases = [
        (
            added(".github/workflows/ci.yml", 5),
            ".github/workflows/ci.yml",
            Touch::Added,
        ),
        (
            modified(".github/workflows/ci.yml", 1, 1),
            ".github/workflows/ci.yml",
            Touch::Modified,
        ),
        (
            file(".github/workflows/ci.yml", Change::Deleted, text(0, 5)),
            ".github/workflows/ci.yml",
            Touch::Deleted,
        ),
        // moved out of a protected place: the issue is about where it was
        (
            file(
                "docs/rules.md",
                Change::Renamed {
                    from: path("AGENTS.md"),
                },
                text(0, 0),
            ),
            "AGENTS.md",
            Touch::Renamed,
        ),
        // moved into a protected place: the issue is about where it is
        (
            file(
                "AGENTS.md",
                Change::Renamed {
                    from: path("docs/rules.md"),
                },
                text(0, 0),
            ),
            "AGENTS.md",
            Touch::Renamed,
        ),
    ];
    for (change, protected, touch) in cases {
        assert_eq!(
            found(&round(vec![change.clone()])),
            [Issue::ProtectedChanged {
                path: path(protected),
                change: touch
            }],
            "{change:?}"
        );
    }
}

#[test]
fn a_protected_name_is_protected_at_any_depth_and_its_neighbours_are_not() {
    assert_eq!(found(&round(vec![modified("docs/team/AGENTS.md", 1, 0)])).len(), 1);
    assert_eq!(found(&round(vec![modified("docs/AGENTS.md.bak", 1, 0)])), []);
    assert_eq!(found(&round(vec![modified("docs/readme.md", 1, 1)])), []);
}

#[test]
fn an_allowed_path_is_no_issue_and_another_one_still_is() {
    let facts = round(vec![
        modified("AGENTS.md", 1, 0),
        modified(".github/workflows/ci.yml", 1, 0),
    ]);

    let issues = assess(&rules(), &facts, &[Subject::Path(path("AGENTS.md"))]);

    assert_eq!(
        issues,
        [Issue::ProtectedChanged {
            path: path(".github/workflows/ci.yml"),
            change: Touch::Modified
        }]
    );
}

// ---- existing tests -------------------------------------------------------------------------------------------------

// Rule: an existing test file changed other than by added lines is an issue only the human may allow; adding lines,
// or a new file, is not.
#[test]
fn an_existing_test_file_with_lines_taken_out_is_an_issue_only_the_human_may_allow() {
    let issues = found(&round(vec![modified("tests/unit/a.bats", 3, 2)]));

    assert_eq!(
        issues,
        [Issue::TestChanged {
            path: path("tests/unit/a.bats"),
            how: TestChange::Edited { removed: 2 }
        }]
    );
    assert_eq!(issues[0].judge(), Judge::Human);
    assert_eq!(issues[0].subject(), Subject::Path(path("tests/unit/a.bats")));
}

#[test]
fn added_lines_a_new_test_file_and_an_unchanged_content_are_no_issue() {
    for change in [
        modified("tests/unit/a.bats", 4, 0),
        added("tests/unit/new.bats", 10),
        added("agentbus/new_test.go", 10),
    ] {
        assert_eq!(found(&round(vec![change.clone()])), [], "{change:?}");
    }
}

#[test]
fn a_deleted_renamed_or_replaced_test_file_is_an_issue() {
    let cases = [
        (
            file("agentbus/a_test.go", Change::Deleted, text(0, 30)),
            Issue::TestChanged {
                path: path("agentbus/a_test.go"),
                how: TestChange::Deleted,
            },
        ),
        (
            file(
                "agentbus/b_test.go",
                Change::Renamed {
                    from: path("agentbus/a_test.go"),
                },
                text(0, 0),
            ),
            Issue::TestChanged {
                path: path("agentbus/a_test.go"),
                how: TestChange::Renamed {
                    to: path("agentbus/b_test.go"),
                },
            },
        ),
        (
            file("tests/fixture.bin", Change::Modified, Lines::Binary),
            Issue::TestChanged {
                path: path("tests/fixture.bin"),
                how: TestChange::EditedBinary,
            },
        ),
    ];
    for (change, issue) in cases {
        assert_eq!(found(&round(vec![change.clone()])), [issue], "{change:?}");
    }
}

// Rule: git lists a file whose mode alone changed (an executable bit) as modified with no line added or removed; for an
// existing test that is a change other than added lines, which only the human may allow. A file that is not a test may.
#[test]
fn a_test_file_git_lists_as_modified_with_no_line_changed_is_an_issue_only_the_human_may_allow() {
    let issues = found(&round(vec![modified("tests/unit/a.bats", 0, 0)]));

    assert_eq!(
        issues,
        [Issue::TestChanged {
            path: path("tests/unit/a.bats"),
            how: TestChange::ModeChanged,
        }]
    );
    assert_eq!(issues[0].judge(), Judge::Human);
    assert_eq!(found(&round(vec![modified("README.md", 0, 0)])), []);
}

// Rule: a change of the mode of an existing test file is for the human to allow even when the file only gains lines: a
// test that is no longer executable may no longer run. The mode of a file that is not a test may change.
#[test]
fn a_test_file_whose_mode_changed_is_an_issue_even_when_it_only_gains_lines() {
    let facts = RoundFacts {
        files: vec![modified("tests/unit/a.bats", 1, 0), modified("README.md", 1, 0)],
        mode_changed: vec![path("tests/unit/a.bats"), path("README.md")],
        ..RoundFacts::default()
    };

    let issues = found(&facts);

    assert_eq!(
        issues,
        [Issue::TestChanged {
            path: path("tests/unit/a.bats"),
            how: TestChange::ModeChanged,
        }]
    );
    assert_eq!(issues[0].judge(), Judge::Human);
}

#[test]
fn a_file_that_is_not_a_test_may_lose_lines() {
    assert_eq!(found(&round(vec![modified("docs/notes.md", 0, 8)])), []);
    assert_eq!(
        found(&round(vec![modified("src/lib.rs", 3, 3), added("tests/new.rs", 4)])),
        []
    );
}

#[test]
fn a_protected_test_file_is_reported_as_protected_only() {
    let facts = round(vec![modified("tests/AGENTS.md", 0, 1)]);

    assert_eq!(
        found(&facts),
        [Issue::ProtectedChanged {
            path: path("tests/AGENTS.md"),
            change: Touch::Modified
        }]
    );
}

#[test]
fn an_allowed_test_file_is_no_issue() {
    let facts = round(vec![modified("tests/a.rs", 0, 2)]);

    assert_eq!(assess(&rules(), &facts, &[Subject::Path(path("tests/a.rs"))]), []);
}

// ---- RED tests that are edited later --------------------------------------------------------------------------------

/// A `RED:` commit `1` that adds `tests/a.rs` and a later commit `2` with `subject` that changes `files`.
fn red_then(subject: &str, files: Vec<FileChange>) -> RoundFacts {
    history(vec![
        commit('1', "", "RED: test a", vec![added("tests/a.rs", 10)]),
        commit('2', "1", subject, files),
    ])
}

// Rule: a later commit that removes or replaces lines of a test file a `RED:` commit touched is an issue the team
// fixes (TDD-14); one that only adds lines is not.
#[test]
fn a_later_commit_that_takes_lines_out_of_a_red_test_is_an_issue_for_the_team() {
    let issues = found(&red_then("GREEN: code a", vec![modified("tests/a.rs", 1, 2)]));

    assert_eq!(
        issues,
        [Issue::RedTestEdited {
            path: path("tests/a.rs"),
            red: id('1'),
            edit: id('2')
        }]
    );
    assert_eq!(issues[0].judge(), Judge::Team);
    assert_eq!(issues[0].subject(), Subject::Path(path("tests/a.rs")));
}

#[test]
fn a_later_commit_that_only_adds_lines_to_a_red_test_is_no_issue() {
    assert_eq!(
        found(&red_then("GREEN: code a", vec![modified("tests/a.rs", 4, 0)])),
        []
    );
}

#[test]
fn a_later_commit_that_deletes_a_red_test_is_an_issue() {
    let issues = found(&red_then(
        "GREEN: drop a",
        vec![file("tests/a.rs", Change::Deleted, text(0, 10))],
    ));

    assert_eq!(issues.len(), 1);
}

#[test]
fn a_test_file_the_red_commit_did_not_touch_may_be_edited() {
    let facts = history(vec![
        commit('1', "", "RED: test a", vec![added("tests/a.rs", 10)]),
        commit('2', "1", "GREEN: code a", vec![modified("tests/other.rs", 1, 1)]),
    ]);

    assert_eq!(found(&facts), []);
}

#[test]
fn a_red_commit_that_touches_no_test_file_protects_nothing() {
    let facts = history(vec![
        commit('1', "", "RED: stub", vec![added("src/lib.rs", 3)]),
        commit(
            '2',
            "1",
            "GREEN: code",
            vec![modified("src/lib.rs", 3, 3), modified("tests/a.rs", 0, 1)],
        ),
    ]);

    assert_eq!(found(&facts), []);
}

#[test]
fn a_commit_that_is_not_after_the_red_commit_is_no_issue() {
    // two branches of members that meet in a merge: neither is later than the other
    let facts = history(vec![
        commit('1', "", "RED: test a", vec![added("tests/a.rs", 10)]),
        commit('2', "", "Member work", vec![modified("tests/a.rs", 0, 3)]),
        commit('3', "12", "Merge", vec![]),
    ]);

    assert_eq!(found(&facts), []);
}

#[test]
fn a_commit_after_a_merge_of_the_red_commit_is_later_than_it() {
    let facts = history(vec![
        commit('1', "", "RED: test a", vec![added("tests/a.rs", 10)]),
        commit('2', "", "Member work", vec![added("src/b.rs", 5)]),
        commit('3', "12", "Merge", vec![]),
        commit('4', "3", "GREEN: code", vec![modified("tests/a.rs", 0, 1)]),
    ]);

    assert_eq!(
        found(&facts),
        [Issue::RedTestEdited {
            path: path("tests/a.rs"),
            red: id('1'),
            edit: id('4')
        }]
    );
}

/// `commit` as a merge that changed `against_each` against each of its parents, in their order.
fn merging(mut commit: CommitFacts, against_each: Vec<Vec<FileChange>>) -> CommitFacts {
    commit.merge_files = against_each;
    commit
}

// Rule: a merge is judged against its first parent, on paths changed by the round.
#[test]
fn a_merge_that_takes_lines_out_of_a_red_test_against_a_parent_that_has_it_is_an_issue() {
    for (red_side, parents) in [("the first parent", "12"), ("the second parent", "21")] {
        let against_red = vec![modified("tests/a.rs", 0, 1)];
        let against_other = vec![added("tests/a.rs", 9), added("src/b.rs", 5)];
        let against_each = if parents == "12" {
            vec![against_red, against_other]
        } else {
            vec![against_other, against_red]
        };
        let mut facts = history(vec![
            commit('1', "", "RED: test a", vec![added("tests/a.rs", 10)]),
            commit('2', "", "Member work", vec![added("src/b.rs", 5)]),
            merging(commit('3', parents, "Merge", vec![]), against_each),
        ]);
        facts.files = vec![added("tests/a.rs", 9)];

        assert_eq!(
            found(&facts),
            if parents == "12" {
                vec![Issue::RedTestEdited {
                    path: path("tests/a.rs"),
                    red: id('1'),
                    edit: id('3'),
                }]
            } else {
                vec![]
            },
            "the RED commit on {red_side}"
        );
    }
}

// Rule: against a parent that does not have the `RED:` commit, a merge's lines are those of the other side: no issue.
#[test]
fn a_merge_that_takes_lines_out_only_against_a_parent_without_the_red_commit_is_no_issue() {
    let facts = history(vec![
        commit('1', "", "RED: test a", vec![modified("tests/a.rs", 4, 0)]),
        commit('2', "", "Member work", vec![added("src/b.rs", 5)]),
        merging(
            commit('3', "12", "Merge", vec![]),
            vec![vec![], vec![modified("tests/a.rs", 4, 2)]],
        ),
    ]);

    assert_eq!(found(&facts), []);
}

#[test]
fn a_test_file_two_red_commits_touched_is_one_issue_per_edit() {
    let facts = history(vec![
        commit('1', "", "RED: test a", vec![added("tests/a.rs", 10)]),
        commit('2', "1", "RED: more of a", vec![modified("tests/a.rs", 5, 0)]),
        commit('3', "2", "GREEN: code", vec![modified("tests/a.rs", 0, 1)]),
    ]);

    assert_eq!(found(&facts).len(), 1);
}

/// The description of a pull request with the section of the tests changed after RED, naming `named`.
fn describing(named: &str) -> String {
    format!(
        "Work of the team.\n\n## Tests changed after RED\n\n- {named}: the assertion was wrong\n\n## Gate\n\nPassed.\n"
    )
}

/// The facts of a `TEST-FIX:` commit `2` of `tests/a.rs` after the `RED:` commit, with `description`.
fn test_fix(subject: &str, files: Vec<FileChange>, description: &str) -> RoundFacts {
    RoundFacts {
        description: description.to_owned(),
        ..red_then(subject, files)
    }
}

// Rule: a `TEST-FIX:` commit that touches test files only and is named under `## Tests changed after RED` may correct
// a test; every other way to edit it is an issue.
#[test]
fn a_test_fix_that_the_description_names_may_edit_a_red_test() {
    // the commit's ID is forty `2`: an abbreviation is the same digit, as many times
    let full = id('2').to_string();
    for named in [
        full.clone(),
        "2".repeat(7),
        "2".repeat(12),
        format!("`{}`", "2".repeat(7)),
        format!("https://github.com/o/r/commit/{full}"),
    ] {
        let facts = test_fix(
            "TEST-FIX: the assertion was wrong",
            vec![modified("tests/a.rs", 1, 1)],
            &describing(&named),
        );

        assert_eq!(found(&facts), [], "named as {named}");
    }
}

#[test]
fn a_test_fix_that_the_description_does_not_name_is_an_issue() {
    let cases = [
        String::new(),
        "Work of the team.\n".to_owned(),
        describing(&id('3').to_string()),
        // too short to name a commit
        describing(&"2".repeat(6)),
        // named, but not under the heading
        format!("## Notes\n\n- {}\n", id('2')),
        // the heading is of another section
        format!("## Tests changed after RED\n\n## Gate\n\n{}\n", id('2')),
    ];
    for description in cases {
        let facts = test_fix(
            "TEST-FIX: the assertion was wrong",
            vec![modified("tests/a.rs", 1, 1)],
            &description,
        );

        assert_eq!(found(&facts).len(), 1, "{description:?}");
    }
}

#[test]
fn a_commit_that_is_not_a_test_fix_is_not_excused_by_being_named() {
    let description = describing(&id('2').to_string());
    let cases = [
        // the subject does not start with the marker
        ("Fix the test", vec![modified("tests/a.rs", 1, 1)]),
        ("TEST-FIX the assertion", vec![modified("tests/a.rs", 1, 1)]),
        ("test-fix: the assertion", vec![modified("tests/a.rs", 1, 1)]),
        // it touches more than test files
        (
            "TEST-FIX: and more",
            vec![modified("tests/a.rs", 1, 1), modified("src/lib.rs", 1, 0)],
        ),
    ];
    for (subject, files) in cases {
        let facts = test_fix(subject, files, &description);

        assert_eq!(found(&facts).len(), 1, "{subject}");
    }
}

// ---- production code without tests ------------------------------------------------------------------------------------

// Rule: a round that changes production code adds a line to a test file, or one of its commits says why not.
#[test]
fn a_round_that_changes_code_and_adds_no_test_line_is_an_issue_for_the_team() {
    let issues = found(&round(vec![modified("src/lib.rs", 5, 1)]));

    assert_eq!(issues, [Issue::NoTests]);
    assert_eq!(issues[0].judge(), Judge::Team);
    assert_eq!(issues[0].subject(), Subject::NoTests);
}

#[test]
fn a_round_that_adds_its_tests_is_no_issue() {
    for tests in [
        added("tests/new.rs", 3),
        modified("agentbus/a_test.go", 2, 0),
        modified("tests/a.rs", 2, 0),
    ] {
        assert_eq!(
            found(&round(vec![modified("src/lib.rs", 5, 1), tests.clone()])),
            [],
            "{tests:?}"
        );
    }
}

#[test]
fn a_test_file_that_only_loses_lines_adds_no_test() {
    let facts = round(vec![modified("src/lib.rs", 5, 1), modified("tests/a.rs", 0, 2)]);

    let issues = found(&facts);

    assert!(issues.contains(&Issue::NoTests), "{issues:?}");
}

#[test]
fn a_round_that_changes_no_code_needs_no_test() {
    for files in [
        vec![modified("docs/notes.md", 5, 0)],
        vec![added("tests/new.rs", 3)],
        vec![modified("README.md", 1, 1), modified("config/agents.toml", 2, 2)],
        vec![],
    ] {
        assert_eq!(found(&round(files.clone())), [], "{files:?}");
    }
}

#[test]
fn deleting_or_renaming_code_is_a_change_of_code() {
    let deleted = round(vec![file("src/old.rs", Change::Deleted, text(0, 9))]);
    let renamed = round(vec![file(
        "docs/old.rs",
        Change::Renamed {
            from: path("src/old.rs"),
        },
        text(0, 0),
    )]);

    assert_eq!(found(&deleted), [Issue::NoTests]);
    assert_eq!(found(&renamed), [Issue::NoTests]);
}

#[test]
fn a_file_that_is_both_a_test_and_code_is_a_test() {
    let rules = Checks {
        test_paths: patterns(&["src/**/tests.rs"]),
        code_paths: patterns(&["src/"]),
        protected_paths: patterns(&[]),
    };

    assert_eq!(assess(&rules, &round(vec![modified("src/a/tests.rs", 3, 0)]), &[]), []);
}

// Rule: a commit that says `Test-First: not possible — <reason>` excuses a round without new test lines.
#[test]
fn a_commit_that_says_why_there_is_no_test_excuses_the_round() {
    let code = vec![modified("src/lib.rs", 5, 1)];
    for message in [
        "Test-First: not possible — layout only",
        "Why.\n\nTest-First: not possible — the change is a line of configuration\n\nAgent: x",
        "Test-First: not possible - ascii dash",
        "Test-First: not possible – en dash",
        "   Test-First: not possible — indented",
    ] {
        let mut facts = history(vec![with_body(commit('1', "", "Change", code.clone()), message)]);
        facts.files.clone_from(&code);

        assert_eq!(found(&facts), [], "{message}");
    }
}

#[test]
fn the_line_of_a_subject_counts_as_well_as_the_body() {
    let mut facts = history(vec![commit(
        '1',
        "",
        "Test-First: not possible — a refactoring",
        vec![],
    )]);
    facts.files = vec![modified("src/lib.rs", 5, 1)];

    assert_eq!(found(&facts), []);
}

#[test]
fn a_line_without_a_reason_or_in_other_words_excuses_nothing() {
    for message in [
        "Test-First: not possible",
        "Test-First: not possible —",
        "Test-First: not possible —   ",
        "Test-First: possible — we did",
        "test-first: not possible — lowercase",
        "Not a Test-First: not possible — mid-line",
        "Test-First not possible — no colon",
    ] {
        let mut facts = history(vec![with_body(commit('1', "", "Change", vec![]), message)]);
        facts.files = vec![modified("src/lib.rs", 5, 1)];

        assert_eq!(found(&facts), [Issue::NoTests], "{message}");
    }
}

#[test]
fn an_allowed_missing_test_is_no_issue() {
    let facts = round(vec![modified("src/lib.rs", 5, 1)]);

    assert_eq!(assess(&rules(), &facts, &[Subject::NoTests]), []);
}

// ---- markers ----------------------------------------------------------------------------------------------------------

fn marked(files: &[&str], lines: Vec<AddedLine>, description: &str) -> RoundFacts {
    RoundFacts {
        files: files
            .iter()
            .map(|name| modified(name, 1, 0))
            .chain([added("tests/new.rs", 1)])
            .collect(),
        added: lines,
        description: description.to_owned(),
        ..RoundFacts::default()
    }
}

// Rule: an added line that skips a test, suppresses a lint or asks whether the code runs under test is an issue the
// team fixes, unless the description names its file.
#[test]
fn an_added_line_that_skips_a_test_is_an_issue_for_the_team() {
    let facts = marked(&[], vec![line("tests/new.rs", 7, "#[ignore]")], "");

    let issues = found(&facts);

    assert_eq!(
        issues,
        [Issue::Marker {
            path: path("tests/new.rs"),
            marker: Marker::SkipsTest,
            line: 7,
            count: 1
        }]
    );
    assert_eq!(issues[0].judge(), Judge::Team);
    assert_eq!(issues[0].subject(), Subject::Path(path("tests/new.rs")));
}

#[test]
fn an_added_line_that_suppresses_a_lint_is_an_issue_in_any_file_of_a_scanned_language() {
    let facts = marked(&["src/lib.rs"], vec![line("src/lib.rs", 3, "#[allow(dead_code)]")], "");

    assert_eq!(
        found(&facts),
        [Issue::Marker {
            path: path("src/lib.rs"),
            marker: Marker::SuppressesLint,
            line: 3,
            count: 1
        }]
    );
}

#[test]
fn the_lines_of_one_file_and_kind_are_one_issue_with_the_first_line_and_the_count() {
    let facts = marked(
        &["src/lib.rs"],
        vec![
            line("src/lib.rs", 9, "#[allow(dead_code)]"),
            line("src/lib.rs", 4, "let x = 1;"),
            line("src/lib.rs", 20, "#[allow(unused)]"),
            line("src/lib.rs", 30, "if cfg!(test) {"),
        ],
        "",
    );

    assert_eq!(
        found(&facts),
        [
            Issue::Marker {
                path: path("src/lib.rs"),
                marker: Marker::SuppressesLint,
                line: 9,
                count: 2
            },
            Issue::Marker {
                path: path("src/lib.rs"),
                marker: Marker::ChecksUnderTest,
                line: 30,
                count: 1
            },
        ]
    );
}

#[test]
fn a_file_the_description_names_may_have_markers_and_another_file_still_may_not() {
    let facts = marked(
        &["src/lib.rs", "src/other.rs"],
        vec![
            line("src/lib.rs", 3, "#[allow(dead_code)]"),
            line("src/other.rs", 5, "#[allow(unused)]"),
        ],
        "Suppressions: `src/lib.rs` keeps an allow until the next item wires it.",
    );

    assert_eq!(
        found(&facts),
        [Issue::Marker {
            path: path("src/other.rs"),
            marker: Marker::SuppressesLint,
            line: 5,
            count: 1
        }]
    );
}

// Rule: the description names a file with its whole path; a longer path that ends with it, or one that goes on after
// it, names another file.
#[test]
fn a_longer_path_that_contains_the_file_does_not_name_it() {
    for description in [
        "Suppressions: `crates/other/src/a.rs` keeps an allow.",
        "Suppressions: crates/other/src/a.rs keeps an allow.",
        "Suppressions: `src/a.rs.orig` keeps an allow.",
        "Suppressions: `src/a.rsx` keeps an allow.",
        "Suppressions: `my-src/a.rs` keeps an allow.",
    ] {
        let facts = marked(
            &["src/a.rs"],
            vec![line("src/a.rs", 3, "#[allow(dead_code)]")],
            description,
        );

        assert_eq!(
            found(&facts),
            [Issue::Marker {
                path: path("src/a.rs"),
                marker: Marker::SuppressesLint,
                line: 3,
                count: 1
            }],
            "{description}"
        );
    }
}

#[test]
fn the_whole_path_names_the_file_wherever_it_stands_in_a_line() {
    for description in [
        "Suppressions: `src/a.rs` keeps an allow.",
        "Suppressions: src/a.rs keeps an allow.",
        "Suppressions: in src/a.rs.",
        "- [`src/a.rs`](https://github.example.com/o/r/blob/abc/src/a.rs) keeps an allow",
        "src/a.rs",
        "(src/a.rs)",
        "Ünïcode: «src/a.rs», kept.",
    ] {
        let facts = marked(
            &["src/a.rs"],
            vec![line("src/a.rs", 3, "#[allow(dead_code)]")],
            description,
        );

        assert_eq!(found(&facts), [], "{description}");
    }
}

// Rule: an added `#[expect(…)]` is a suppression the description has to name, as an `#[allow(…)]` is.
#[test]
fn an_added_expect_attribute_is_an_issue_unless_the_description_names_its_file() {
    let lines = || vec![line("src/a.rs", 4, "#[expect(dead_code, reason = \"wired later\")]")];

    assert_eq!(
        found(&marked(&["src/a.rs"], lines(), "No suppression.")),
        [Issue::Marker {
            path: path("src/a.rs"),
            marker: Marker::SuppressesLint,
            line: 4,
            count: 1
        }]
    );
    assert_eq!(
        found(&marked(
            &["src/a.rs"],
            lines(),
            "Suppressions: `src/a.rs` until the next item."
        )),
        []
    );
}

/// The added lines of `src/a.rs` from line 10 on: an attribute that rustfmt wrapped, applying `applied`, and the item it
/// is on.
fn wrapped_cfg_attr(applied: &str) -> Vec<AddedLine> {
    [
        "    #[cfg_attr(",
        "        not(test),",
        applied,
        "    )]",
        "    fn wired_later() {}",
    ]
    .into_iter()
    .zip(10..)
    .map(|(text, number)| line("src/a.rs", number, text))
    .collect()
}

// Rule: an attribute that rustfmt wraps over several lines — `#[cfg_attr(` alone on its line, what it applies on the
// lines after it — is read as one line, at the number of its first.
#[test]
fn a_wrapped_cfg_attr_that_suppresses_a_lint_is_an_issue_at_its_first_line() {
    let lines =
        wrapped_cfg_attr("        expect(dead_code, reason = \"wired in part 3/4, when the daemon reads the answer\")");

    assert_eq!(
        found(&marked(&["src/a.rs"], lines, "")),
        [Issue::Marker {
            path: path("src/a.rs"),
            marker: Marker::SuppressesLint,
            line: 10,
            count: 1
        }]
    );
}

#[test]
fn a_wrapped_cfg_attr_that_skips_a_test_is_an_issue_at_its_first_line() {
    let lines =
        wrapped_cfg_attr("        ignore = \"needs a terminal that the machines of the continuous integration lack\"");

    assert_eq!(
        found(&marked(&["src/a.rs"], lines, "")),
        [Issue::Marker {
            path: path("src/a.rs"),
            marker: Marker::SkipsTest,
            line: 10,
            count: 1
        }]
    );
}

#[test]
fn a_wrapped_cfg_attr_that_applies_no_marker_or_is_in_a_named_file_is_no_issue() {
    let derive = wrapped_cfg_attr("        derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)");
    let expect = wrapped_cfg_attr("        expect(dead_code, reason = \"wired later\")");

    assert_eq!(found(&marked(&["src/a.rs"], derive, "")), []);
    assert_eq!(
        found(&marked(&["src/a.rs"], expect, "Suppressions: `src/a.rs`, wired later.")),
        []
    );
}

// Rule: a wrapped attribute ends with its `)]` line, or where the added lines stop following each other: a later line is
// read on its own.
#[test]
fn a_line_after_the_end_or_a_gap_is_not_part_of_a_wrapped_attribute() {
    let mut after_end = wrapped_cfg_attr("        derive(Debug)");
    after_end.push(line("src/a.rs", 15, "    let level = allow(Level::Warn);"));
    let after_gap = vec![
        line("src/a.rs", 10, "#[cfg_attr("),
        line("src/a.rs", 30, "    let level = allow(Level::Warn);"),
    ];

    assert_eq!(found(&marked(&["src/a.rs"], after_end, "")), []);
    assert_eq!(found(&marked(&["src/a.rs"], after_gap, "")), []);
}

#[test]
fn a_file_with_an_allowed_subject_may_have_markers() {
    let facts = marked(&["src/lib.rs"], vec![line("src/lib.rs", 3, "#[allow(dead_code)]")], "");

    assert_eq!(assess(&rules(), &facts, &[Subject::Path(path("src/lib.rs"))]), []);
}

// Rule: only production code is asked whether it runs under test; a test, or a file that is neither, may.
#[test]
fn only_production_code_may_not_ask_whether_it_runs_under_test() {
    let facts = marked(
        &["src/lib.rs"],
        vec![
            line("src/lib.rs", 1, "if cfg!(test) {"),
            line("tests/new.rs", 2, "if cfg!(test) {"),
            line("tools/helper.rs", 3, "if cfg!(test) {"),
        ],
        "",
    );

    assert_eq!(
        found(&facts),
        [Issue::Marker {
            path: path("src/lib.rs"),
            marker: Marker::ChecksUnderTest,
            line: 1,
            count: 1
        }]
    );
}

#[test]
fn lines_of_a_language_without_markers_are_no_issue() {
    let facts = marked(&[], vec![line("docs/notes.md", 1, "#[ignore] //nolint")], "");

    assert_eq!(found(&facts), []);
}

// ---- order ------------------------------------------------------------------------------------------------------------

// Rule: the issues come in the order of the rules, so that the human's question and the team's message are stable.
#[test]
fn the_issues_come_in_the_order_of_the_rules() {
    let facts = RoundFacts {
        files: vec![
            modified("src/lib.rs", 5, 1),
            modified("AGENTS.md", 1, 0),
            modified("tests/b.rs", 0, 3),
        ],
        commits: vec![
            commit('1', "", "RED: a", vec![added("tests/a.rs", 4)]),
            commit('2', "1", "GREEN: a", vec![modified("tests/a.rs", 0, 1)]),
        ],
        added: vec![line("src/lib.rs", 2, "#[allow(dead_code)]")],
        description: String::new(),
        mode_changed: Vec::new(),
        inline_tests: Vec::new(),
    };

    let kinds: Vec<&str> = found(&facts)
        .iter()
        .map(|issue| match issue {
            Issue::ProtectedChanged { .. } => "protected",
            Issue::TestChanged { .. } => "test changed",
            Issue::RemovedTest { .. } => "removed test",
            Issue::RedTestEdited { .. } => "red edited",
            Issue::NoTests => "no tests",
            Issue::CodeBeforeRed { .. } => "code before red",
            Issue::Marker { .. } => "marker",
            Issue::VersionNotRaised { .. } | Issue::VersionRaisedWithoutChange { .. } => "version",
            Issue::ReleaseFragmentMissing { .. }
            | Issue::ReleaseFragmentInvalid { .. }
            | Issue::ReleaseFragmentTags { .. }
            | Issue::ReleaseFragmentWithoutCode { .. }
            | Issue::ReleaseFileTouched { .. } => "release",
        })
        .collect();

    assert_eq!(kinds, ["protected", "test changed", "red edited", "no tests", "marker"]);
}

#[test]
fn a_round_with_nothing_changed_has_no_issue() {
    assert_eq!(found(&RoundFacts::default()), []);
}

// Rule: a subject is serialized as it is recorded for an item: a path as an object, the lack of tests as a word.
#[test]
fn a_subject_is_written_as_json_and_read_back() {
    let subjects = [Subject::Path(path("tests/a.rs")), Subject::NoTests];

    let json = serde_json::to_string(&subjects).unwrap();

    assert_eq!(json, r#"[{"path":"tests/a.rs"},"no_tests"]"#);
    assert_eq!(serde_json::from_str::<Vec<Subject>>(&json).unwrap(), subjects);
}

// Rule: a path that ends in `~`, `+` or `%` is another file than the one it begins like: naming a backup file does not
// name the original.
#[test]
fn a_path_that_goes_on_with_punctuation_of_file_names_does_not_name_the_file() {
    for description in [
        "Suppressions: `src/a.rs~` keeps an allow.",
        "Suppressions: `src/a.rs+` keeps an allow.",
        "Suppressions: `src/a.rs%` keeps an allow.",
        "Suppressions: `~src/a.rs` keeps an allow.",
    ] {
        let facts = marked(
            &["src/a.rs"],
            vec![line("src/a.rs", 3, "#[allow(dead_code)]")],
            description,
        );

        assert_eq!(
            found(&facts),
            [Issue::Marker {
                path: path("src/a.rs"),
                marker: Marker::SuppressesLint,
                line: 3,
                count: 1
            }],
            "{description}"
        );
    }
}

/// The lines of `src/a.rs` that a round left as they were around the one it added: an attribute that rustfmt wrapped, and
/// the item it is on, from line 10 on; `new_line` is the line the round put at 12.
fn around_added(new_line: &str) -> (RoundFacts, Vec<UnchangedLine>) {
    let kept = |number: u32, text: &str| UnchangedLine {
        path: path("src/a.rs"),
        number,
        text: text.to_owned(),
    };
    let facts = RoundFacts {
        files: vec![modified("src/a.rs", 1, 1), added("tests/new.rs", 1)],
        added: vec![line("src/a.rs", 12, new_line)],
        ..RoundFacts::default()
    };
    let unchanged = vec![
        kept(10, "    #[cfg_attr("),
        kept(11, "        not(test),"),
        kept(13, "    )]"),
        kept(14, "    fn wired_later() {}"),
    ];
    (facts, unchanged)
}

/// The issues the checks find in `facts` with the `unchanged` lines around the added ones.
fn found_near(facts: &RoundFacts, unchanged: &[UnchangedLine]) -> Vec<Issue> {
    assess_near(&rules(), facts, unchanged, &[])
}

// Rule: a line the round added to an attribute that was there already is read with the attribute, as one line, at the
// number of its first.
#[test]
fn an_added_line_in_an_existing_wrapped_cfg_attr_is_read_with_its_attribute() {
    let (facts, unchanged) = around_added("        expect(dead_code, reason = \"wired later\"),");

    assert_eq!(
        found_near(&facts, &unchanged),
        [Issue::Marker {
            path: path("src/a.rs"),
            marker: Marker::SuppressesLint,
            line: 10,
            count: 1
        }]
    );
}

#[test]
fn an_added_line_in_a_wrapped_cfg_attr_that_applies_no_marker_or_in_a_named_file_is_no_issue() {
    let (derive, derive_around) = around_added("        derive(Debug, Clone),");
    let (mut named, named_around) = around_added("        expect(dead_code, reason = \"wired later\"),");
    named.description = "Suppressions: `src/a.rs`, wired later.".to_owned();

    assert_eq!(found_near(&derive, &derive_around), []);
    assert_eq!(found_near(&named, &named_around), []);
}

#[test]
fn an_unchanged_marker_near_an_added_line_that_is_no_part_of_its_attribute_is_no_issue() {
    let (facts, mut unchanged) = around_added("    let level = Level::Warn;");
    unchanged.push(UnchangedLine {
        path: path("src/a.rs"),
        number: 9,
        text: "    #[allow(dead_code)]".to_owned(),
    });
    unchanged.sort_by_key(|kept| kept.number);

    assert_eq!(found_near(&facts, &unchanged), []);
}

// Rule: a description names a file by the whole token that holds its path: what goes on with any punctuation that a file
// name may have — `@`, `$`, `^`, `&`, `!` inside the token — makes it another file's path.
#[test]
fn a_path_that_goes_on_with_any_punctuation_of_file_names_does_not_name_the_file() {
    for description in [
        "Suppressions: `src/a.rs@backup` keeps an allow.",
        "Suppressions: `src/a.rs@2` keeps an allow.",
        "Suppressions: `src/a.rs$old` keeps an allow.",
        "Suppressions: `src/a.rs^` keeps an allow.",
        "Suppressions: `src/a.rs&b` keeps an allow.",
        "Suppressions: src/a.rs!x keeps an allow.",
        "Suppressions: `@src/a.rs` keeps an allow.",
        "Suppressions: `$src/a.rs` keeps an allow.",
    ] {
        let facts = marked(
            &["src/a.rs"],
            vec![line("src/a.rs", 3, "#[allow(dead_code)]")],
            description,
        );

        assert_eq!(
            found(&facts),
            [Issue::Marker {
                path: path("src/a.rs"),
                marker: Marker::SuppressesLint,
                line: 3,
                count: 1
            }],
            "{description}"
        );
    }
}

// Rule: the delimiters of prose and of markdown end a path token, and so do the dots, marks and bangs of a sentence.
#[test]
fn a_path_between_delimiters_of_prose_and_markdown_names_the_file() {
    for description in [
        "Suppressions: src/a.rs, src/b.rs.",
        "Suppressions: `src/a.rs`:42 keeps an allow.",
        "See src/a.rs#L5 for the allow.",
        "Suppressions: **src/a.rs** keeps an allow.",
        "| src/a.rs | allow |",
        "|src/a.rs| allow |",
        "Is the allow in src/a.rs? Yes!",
        "The allow stays in src/a.rs!",
        "path=src/a.rs;",
        "Suppressions: \"src/a.rs\" and 'src/a.rs'.",
        "Suppressions: <src/a.rs> {src/a.rs} [src/a.rs]",
    ] {
        let facts = marked(
            &["src/a.rs"],
            vec![line("src/a.rs", 3, "#[allow(dead_code)]")],
            description,
        );

        assert_eq!(found(&facts), [], "{description}");
    }
}

#[test]
fn merge_edits_are_scoped_to_first_parent_and_the_round_diff() {
    for (first, second, changed, expected) in [
        (vec![], vec![modified("tests/a.rs", 0, 1)], true, vec![]),
        (vec![modified("tests/a.rs", 0, 1)], vec![], false, vec![]),
        (
            vec![modified("tests/a.rs", 0, 1)],
            vec![],
            true,
            vec![Issue::RedTestEdited {
                path: path("tests/a.rs"),
                red: id('1'),
                edit: id('3'),
            }],
        ),
    ] {
        let mut facts = history(vec![
            commit('1', "", "RED: test a", vec![added("tests/a.rs", 10)]),
            commit('2', "", "Base work", vec![added("src/b.rs", 5)]),
            merging(commit('3', "12", "Merge base", vec![]), vec![first, second]),
        ]);
        if changed {
            facts.files = vec![added("tests/a.rs", 9)];
        }
        assert_eq!(found(&facts), expected);
    }
}

#[test]
fn issue_kinds_ignore_paths_counts_and_commits_but_preserve_test_change_variants() {
    let changes = [
        TestChange::Deleted,
        TestChange::Renamed {
            to: path("tests/to.rs"),
        },
        TestChange::Edited { removed: 1 },
        TestChange::EditedBinary,
        TestChange::ModeChanged,
    ];
    for (i, how) in changes.iter().enumerate() {
        let first = Issue::TestChanged {
            path: path("tests/a.rs"),
            how: how.clone(),
        };
        let second = Issue::TestChanged {
            path: path("tests/b.rs"),
            how: how.clone(),
        };
        assert_eq!(first.kind(), second.kind());
        for other in changes.iter().skip(i + 1) {
            assert_ne!(
                first.kind(),
                Issue::TestChanged {
                    path: path("tests/a.rs"),
                    how: other.clone()
                }
                .kind()
            );
        }
    }
    assert_eq!(
        Issue::TestChanged {
            path: path("tests/a.rs"),
            how: TestChange::Edited { removed: 1 }
        }
        .kind(),
        Issue::TestChanged {
            path: path("tests/b.rs"),
            how: TestChange::Edited { removed: 99 }
        }
        .kind()
    );
    assert_eq!(
        Issue::ProtectedChanged {
            path: path("AGENTS.md"),
            change: Touch::Modified
        }
        .kind(),
        IssueKind::ProtectedChanged
    );
    assert_eq!(
        Issue::RedTestEdited {
            path: path("tests/a.rs"),
            red: id('1'),
            edit: id('2')
        }
        .kind(),
        Issue::RedTestEdited {
            path: path("tests/b.rs"),
            red: id('3'),
            edit: id('4')
        }
        .kind()
    );
    assert_eq!(Issue::NoTests.kind(), IssueKind::NoTests);
}

#[test]
fn task_allowances_cover_only_path_changes_and_leave_other_tests_and_markers() {
    let allowances = [crate::task_allowance::TaskAllowance::parse("tests/*.golden").unwrap()];
    let mut facts = round(vec![
        modified("tests/one.golden", 1, 1),
        modified("tests/other.txt", 1, 1),
    ]);
    facts.added.push(line("tests/one.golden", 1, "#[ignore]"));
    let issues = found(&facts);
    let remaining: Vec<_> = issues
        .iter()
        .filter(|issue| issue.allowed_beforehand(&allowances).is_none())
        .collect();
    assert_eq!(
        remaining,
        vec![&Issue::TestChanged {
            path: path("tests/other.txt"),
            how: TestChange::Edited { removed: 1 }
        }]
    );
    for issue in [
        Issue::Marker {
            path: path("tests/one.golden"),
            marker: Marker::SkipsTest,
            line: 1,
            count: 1,
        },
        Issue::NoTests,
    ] {
        assert_eq!(issue.allowed_beforehand(&allowances), None);
    }
    for issue in [
        Issue::ProtectedChanged {
            path: path("tests/one.golden"),
            change: Touch::Modified,
        },
        Issue::RedTestEdited {
            path: path("tests/one.golden"),
            red: id('a'),
            edit: id('b'),
        },
        Issue::TestChanged {
            path: path("tests/one.golden"),
            how: TestChange::Deleted,
        },
        Issue::TestChanged {
            path: path("tests/one.golden"),
            how: TestChange::Renamed {
                to: path("tests/two.golden"),
            },
        },
    ] {
        assert_eq!(issue.allowed_beforehand(&allowances), allowances.first());
    }
}

// Rule: a file moved from one protected place into another is an issue for each end; an allowance for the old place
// does not cover the new one.
#[test]
fn a_move_between_two_protected_places_is_an_issue_for_each_end() {
    let facts = round(vec![file(
        "AGENTS.md",
        Change::Renamed {
            from: path(".github/ci.yml"),
        },
        text(0, 0),
    )]);
    let issues = found(&facts);
    assert_eq!(
        issues,
        vec![
            Issue::ProtectedChanged {
                path: path(".github/ci.yml"),
                change: Touch::Renamed,
            },
            Issue::ProtectedChanged {
                path: path("AGENTS.md"),
                change: Touch::Renamed,
            },
        ]
    );
    let allowances = [crate::task_allowance::TaskAllowance::parse(".github/ci.yml").unwrap()];
    let remaining: Vec<_> = issues
        .iter()
        .filter(|issue| issue.allowed_beforehand(&allowances).is_none())
        .collect();
    assert_eq!(
        remaining,
        vec![&Issue::ProtectedChanged {
            path: path("AGENTS.md"),
            change: Touch::Renamed,
        }]
    );
}

// Rule: an allowance holds while the file only gains lines; any other change takes it back, and so does a weakened test.
#[test]
fn an_allowance_holds_only_while_the_file_gains_lines() {
    let file = |change: Change, lines: Lines| FileChange {
        path: path("tests/existing.txt"),
        change,
        lines,
    };
    let gained = Lines::Text { added: 2, removed: 0 };
    let plain: &[&str] = &["fn a() {}", "    assert!(true);"];
    let cases: Vec<(&str, FileChange, &[&str], bool)> = vec![
        ("lines added only", file(Change::Modified, gained), plain, true),
        (
            "one line removed",
            file(Change::Modified, Lines::Text { added: 2, removed: 1 }),
            plain,
            false,
        ),
        (
            "one line replaced",
            file(Change::Modified, Lines::Text { added: 1, removed: 1 }),
            plain,
            false,
        ),
        (
            "deleted",
            file(Change::Deleted, Lines::Text { added: 0, removed: 5 }),
            &[],
            false,
        ),
        (
            "renamed",
            FileChange {
                path: path("tests/new.txt"),
                change: Change::Renamed {
                    from: path("tests/existing.txt"),
                },
                lines: Lines::Text { added: 1, removed: 0 },
            },
            plain,
            false,
        ),
        ("binary", file(Change::Modified, Lines::Binary), &[], false),
        (
            "mode only",
            file(Change::Modified, Lines::Text { added: 0, removed: 0 }),
            &[],
            false,
        ),
        ("added file", file(Change::Added, gained), plain, false),
        ("added ignore", file(Change::Modified, gained), &["#[ignore]"], false),
        ("added cfg", file(Change::Modified, gained), &["#[cfg(test)]"], false),
        ("added return", file(Change::Modified, gained), &["    return;"], false),
        (
            "added return ok",
            file(Change::Modified, gained),
            &["return Ok(());"],
            false,
        ),
        (
            "added should_panic",
            file(Change::Modified, gained),
            &["#[should_panic]"],
            false,
        ),
    ];
    for (case, change, added, holds) in cases {
        assert_eq!(allowance_holds(&change, added), holds, "{case}");
    }
}

// Rule: an allowance of a test file holds while the round takes out of it no base line beyond those the human allowed,
// and adds no weakening line.
#[test]
fn an_allowance_is_kept_while_no_more_base_lines_are_taken_out() {
    type Case<'a> = (&'a str, &'a [&'a str], &'a [&'a str], &'a [&'a str], bool);
    let cases: Vec<Case<'_>> = vec![
        (
            "the same lines out, lines added",
            &["a", "b"],
            &["a", "b"],
            &["x"],
            true,
        ),
        ("fewer lines out", &["a", "b"], &["a"], &[], true),
        ("another line out", &["a", "b"], &["a", "c"], &[], false),
        ("a line out twice", &["a", "b"], &["a", "a"], &[], false),
        ("no line out now", &["a", "b"], &[], &[], true),
        (
            "a weakening line added",
            &["a", "b"],
            &["a", "b"],
            &["    #[ignore]"],
            false,
        ),
        ("a return added", &["a", "b"], &["a", "b"], &["return;"], false),
    ];
    for (case, at_allowance, now, added, kept) in cases {
        assert_eq!(allowance_kept(at_allowance, now, added), kept, "{case}");
    }
}

/// Two identical base lines taken out at the allowance cover two identical lines taken out now: the count of each line
/// text counts, not only its presence.
#[test]
fn an_allowance_counts_identical_base_lines_taken_out() {
    assert!(allowance_kept(&["a", "a"], &["a", "a"], &[]));
    assert!(!allowance_kept(&["a", "a"], &["a", "a", "a"], &[]));
}

// The version rule: a round that changes the code of a versioned directory raises its version by one minor.

use super::versions::{package_version, version_candidates, version_issues};

fn version(text: &str) -> CrateVersion {
    package_version(&format!("[package]\nversion = \"{text}\"\n")).expect("a version")
}

/// Crates live in `crates/NAME`; their tests are under `tests/` and in `tests.rs`.
fn crate_rules() -> Checks {
    Checks {
        test_paths: patterns(&["crates/*/tests/", "crates/*/src/tests.rs"]),
        code_paths: patterns(&["crates/"]),
        protected_paths: patterns(&[]),
    }
}

/// The versions of `crates/a` that git read: `base` and `head`.
fn crate_a(base: Option<&str>, head: Option<&str>) -> DirVersions {
    DirVersions {
        dir: path("crates/a"),
        base: base.map(version),
        head: head.map(version),
    }
}

/// The files a round changes and the versions git read for its directories.
struct VersionedRound {
    files: Vec<FileChange>,
    versions: Vec<DirVersions>,
}

fn versioned_round(files: Vec<FileChange>, versions: Vec<DirVersions>) -> VersionedRound {
    VersionedRound { files, versions }
}

fn version_issues_of(versioned: &PathPatterns, round: &VersionedRound) -> Vec<Issue> {
    version_issues(versioned, &crate_rules(), &round.files, &round.versions)
}

fn not_raised(base: &str, head: &str) -> Issue {
    Issue::VersionNotRaised {
        dir: path("crates/a"),
        base: version(base),
        head: version(head),
    }
}

#[test]
#[expect(clippy::type_complexity, reason = "table test tuple of input and expected issues")]
#[expect(clippy::too_many_lines, reason = "table test of every row of the version rule")]
fn version_rule_table() {
    let code = || modified("crates/a/src/lib.rs", 3, 1);
    let test = || modified("crates/a/tests/it.rs", 3, 0);
    let manifest = || modified("crates/a/Cargo.toml", 1, 1);
    let elsewhere = || modified("docs/a.md", 3, 0);
    let without_change = Issue::VersionRaisedWithoutChange { dir: path("crates/a") };
    let cases: Vec<(&str, Vec<FileChange>, Option<&str>, Option<&str>, Vec<Issue>)> = vec![
        (
            "code changed, minor + 1 and patch 0",
            vec![code(), manifest()],
            Some("0.5.3"),
            Some("0.6.0"),
            vec![],
        ),
        (
            "code changed, version unchanged",
            vec![code()],
            Some("0.5.3"),
            Some("0.5.3"),
            vec![not_raised("0.5.3", "0.5.3")],
        ),
        (
            "code changed, raised by a patch",
            vec![code(), manifest()],
            Some("0.5.3"),
            Some("0.5.4"),
            vec![not_raised("0.5.3", "0.5.4")],
        ),
        (
            "code changed, raised by 0.2.0",
            vec![code(), manifest()],
            Some("0.5.3"),
            Some("0.7.0"),
            vec![not_raised("0.5.3", "0.7.0")],
        ),
        (
            "code changed, minor + 1 but patch not 0",
            vec![code(), manifest()],
            Some("0.5.3"),
            Some("0.6.1"),
            vec![not_raised("0.5.3", "0.6.1")],
        ),
        (
            "code changed, major changed",
            vec![code(), manifest()],
            Some("0.5.3"),
            Some("1.6.0"),
            vec![not_raised("0.5.3", "1.6.0")],
        ),
        (
            "code changed, version lowered",
            vec![code(), manifest()],
            Some("0.5.3"),
            Some("0.4.0"),
            vec![not_raised("0.5.3", "0.4.0")],
        ),
        (
            "a code file renamed",
            vec![file(
                "crates/a/src/new.rs",
                Change::Renamed {
                    from: path("crates/a/src/old.rs"),
                },
                text(0, 0),
            )],
            Some("0.5.3"),
            Some("0.5.3"),
            vec![not_raised("0.5.3", "0.5.3")],
        ),
        (
            "only tests changed, version unchanged",
            vec![test()],
            Some("0.5.3"),
            Some("0.5.3"),
            vec![],
        ),
        (
            "only tests changed, version raised",
            vec![test(), manifest()],
            Some("0.5.3"),
            Some("0.6.0"),
            vec![without_change.clone()],
        ),
        (
            "only the manifest changed, version raised",
            vec![manifest()],
            Some("0.5.3"),
            Some("0.6.0"),
            vec![without_change],
        ),
        (
            "only the manifest changed, version unchanged",
            vec![manifest()],
            Some("0.5.3"),
            Some("0.5.3"),
            vec![],
        ),
        (
            "nothing changed in the directory, version unchanged",
            vec![elsewhere()],
            Some("0.5.3"),
            Some("0.5.3"),
            vec![],
        ),
        ("a directory without a Cargo.toml", vec![code()], None, None, vec![]),
        (
            "a new crate has no version to raise",
            vec![code(), added("crates/a/Cargo.toml", 5)],
            None,
            Some("0.1.0"),
            vec![],
        ),
        (
            "a crate that is gone has no version to raise",
            vec![file("crates/a/src/lib.rs", Change::Deleted, text(0, 9))],
            Some("0.5.3"),
            None,
            vec![],
        ),
    ];

    for (name, files, base, head, expected) in cases {
        let facts = versioned_round(files, vec![crate_a(base, head)]);

        assert_eq!(version_issues_of(&patterns(&["crates/*"]), &facts), expected, "{name}");
        assert_eq!(
            version_issues_of(&patterns(&[]), &facts),
            [],
            "{name}: with the key empty"
        );
    }
}

#[test]
fn a_version_whose_minor_cannot_be_raised_is_never_accepted_unchanged() {
    let maximum = format!("0.{}.0", u64::MAX);
    let facts = versioned_round(
        vec![modified("crates/a/src/lib.rs", 3, 1)],
        vec![crate_a(Some(&maximum), Some(&maximum))],
    );

    assert_eq!(
        version_issues_of(&patterns(&["crates/*"]), &facts),
        [not_raised(&maximum, &maximum)]
    );
}

#[test]
fn the_version_rule_leaves_a_directory_that_the_key_does_not_name() {
    let facts = versioned_round(
        vec![modified("crates/a/src/lib.rs", 3, 1)],
        vec![crate_a(Some("0.5.3"), Some("0.5.3"))],
    );

    assert_eq!(version_issues_of(&patterns(&["tools/*"]), &facts), []);
}

#[test]
fn the_version_rule_judges_each_directory_on_its_own() {
    let facts = versioned_round(
        vec![
            modified("crates/a/src/lib.rs", 3, 1),
            modified("crates/b/src/lib.rs", 3, 1),
        ],
        vec![
            crate_a(Some("0.5.3"), Some("0.5.3")),
            DirVersions {
                dir: path("crates/b"),
                base: Some(version("1.2.0")),
                head: Some(version("1.3.0")),
            },
        ],
    );

    assert_eq!(
        version_issues_of(&patterns(&["crates/*"]), &facts),
        [not_raised("0.5.3", "0.5.3")]
    );
}

#[test]
fn a_version_issue_is_the_teams_to_fix_and_is_about_its_directory() {
    let issues = [
        not_raised("0.5.3", "0.5.3"),
        Issue::VersionRaisedWithoutChange { dir: path("crates/a") },
    ];

    for issue in issues {
        assert_eq!(issue.judge(), Judge::Team, "{issue:?}");
        assert_eq!(issue.subject(), Subject::Path(path("crates/a")), "{issue:?}");
    }
}

#[test]
fn package_version_reads_the_version_line_of_the_package_table() {
    let cases = [
        (
            "[package]\nname = \"a\"\nversion = \"0.185.0\"\nedition = \"2024\"\n",
            Some((0, 185, 0)),
        ),
        ("[package]\nversion=\"1.2.3\"\n", Some((1, 2, 3))),
        ("[package]\n  version  =  \"1.2.3\"  # the last\n", Some((1, 2, 3))),
        (
            "[dependencies]\nserde = { version = \"1.0.0\" }\n[package]\nversion = \"2.0.1\"\n",
            Some((2, 0, 1)),
        ),
        ("[package]\nversion.workspace = true\n", None),
        ("[package]\nname = \"a\"\n[dependencies.x]\nversion = \"9.9.9\"\n", None),
        ("[workspace]\nversion = \"1.0.0\"\n", None),
        ("[package]\nversion = \"1.0.0-beta\"\n", None),
        ("[package]\nversion = \"1.0\"\n", None),
        ("[package]\nversion = \"1.x.0\"\n", None),
        ("", None),
    ];

    for (manifest, expected) in cases {
        assert_eq!(
            package_version(manifest).map(|found| (found.major, found.minor, found.patch)),
            expected,
            "{manifest:?}"
        );
    }
}

#[test]
fn a_raised_version_is_the_next_minor_with_patch_zero() {
    assert_eq!(version("0.185.7").raised(), version("0.186.0"));
    assert_eq!(version("3.0.0").raised().to_string(), "3.1.0");
}

#[test]
fn version_candidates_are_the_named_directories_that_hold_a_changed_file() {
    let files = vec![
        modified("crates/a/src/deep/x.rs", 1, 0),
        modified("crates/a/Cargo.toml", 1, 1),
        added("crates/b/src/y.rs", 3),
        modified("docs/z.md", 1, 0),
        file(
            "docs/moved.rs",
            Change::Renamed {
                from: path("crates/c/src/old.rs"),
            },
            text(0, 0),
        ),
    ];

    assert_eq!(
        version_candidates(&patterns(&["crates/*"]), &files),
        [path("crates/a"), path("crates/b"), path("crates/c")]
    );
    assert_eq!(version_candidates(&patterns(&[]), &files), []);
}

/// The version of `crates/a` at the tip of the target branch.
fn target_a(text: Option<&str>) -> TargetVersion {
    TargetVersion {
        dir: path("crates/a"),
        version: text.map(version),
    }
}

fn version_issues_against(round: &VersionedRound, target: &[TargetVersion]) -> Vec<Issue> {
    super::versions::version_issues_against_target(
        &patterns(&["crates/*"]),
        &crate_rules(),
        &round.files,
        &round.versions,
        target,
    )
}

#[test]
fn a_branch_behind_a_target_that_raised_the_version_raises_from_the_target() {
    let code = || modified("crates/a/src/lib.rs", 3, 1);
    let taken = versioned_round(vec![code()], vec![crate_a(Some("0.5.0"), Some("0.6.0"))]);
    let next = versioned_round(vec![code()], vec![crate_a(Some("0.5.0"), Some("0.7.0"))]);

    assert_eq!(
        version_issues_against(&taken, &[target_a(Some("0.6.0"))]),
        [not_raised("0.6.0", "0.6.0")]
    );
    assert_eq!(version_issues_against(&next, &[target_a(Some("0.6.0"))]), []);
}

#[test]
fn a_target_at_the_merge_base_version_judges_as_the_merge_base() {
    let code = || modified("crates/a/src/lib.rs", 3, 1);
    let raised = versioned_round(vec![code()], vec![crate_a(Some("0.5.0"), Some("0.6.0"))]);
    let kept = versioned_round(vec![code()], vec![crate_a(Some("0.5.0"), Some("0.5.0"))]);

    assert_eq!(version_issues_against(&raised, &[target_a(Some("0.5.0"))]), []);
    assert_eq!(
        version_issues_against(&kept, &[target_a(Some("0.5.0"))]),
        [not_raised("0.5.0", "0.5.0")]
    );
}

#[test]
fn a_target_without_the_version_or_older_than_the_merge_base_leaves_the_merge_base() {
    let round = versioned_round(
        vec![modified("crates/a/src/lib.rs", 3, 1)],
        vec![crate_a(Some("0.5.0"), Some("0.6.0"))],
    );

    assert_eq!(version_issues_against(&round, &[]), []);
    assert_eq!(version_issues_against(&round, &[target_a(None)]), []);
    assert_eq!(version_issues_against(&round, &[target_a(Some("0.4.0"))]), []);
}

#[test]
fn a_round_of_tests_alone_behind_a_raised_target_keeps_its_version() {
    let round = versioned_round(
        vec![modified("crates/a/tests/it.rs", 3, 0)],
        vec![crate_a(Some("0.5.0"), Some("0.5.0"))],
    );

    assert_eq!(version_issues_against(&round, &[target_a(Some("0.6.0"))]), []);
}

#[test]
fn version_only_manifest_change_accepts_only_a_single_line_version_change_in_a_versioned_manifest() {
    use super::versions::version_only_manifest_change;

    let raised = [crate_a(Some("0.5.3"), Some("0.6.0"))];
    let equal = [crate_a(Some("0.5.3"), Some("0.5.3"))];
    let no_base = [crate_a(None, Some("0.6.0"))];
    let no_head = [crate_a(Some("0.5.3"), None)];

    assert!(version_only_manifest_change(
        &modified("crates/a/Cargo.toml", 1, 1),
        &raised,
    ));
    assert!(!version_only_manifest_change(
        &modified("crates/a/Cargo.toml", 2, 1),
        &raised,
    ));
    assert!(!version_only_manifest_change(&modified("Cargo.toml", 1, 1), &raised,));
    assert!(!version_only_manifest_change(
        &modified("crates/a/Cargo.toml", 1, 1),
        &equal,
    ));
    assert!(!version_only_manifest_change(
        &modified("crates/a/Cargo.toml", 1, 1),
        &no_base,
    ));
    assert!(!version_only_manifest_change(
        &modified("crates/a/Cargo.toml", 1, 1),
        &no_head,
    ));
    assert!(!version_only_manifest_change(
        &modified("crates/a/src/lib.rs", 1, 1),
        &raised,
    ));
    assert!(!version_only_manifest_change(
        &FileChange {
            path: path("crates/a/Cargo.toml"),
            change: Change::Added,
            lines: Lines::Text { added: 1, removed: 1 },
        },
        &raised,
    ));
}

// ---- production code before its RED commit ----------------------------------------------------------------------------

/// A round made of `commits`: its files are the files of its commits.
fn of_commits(commits: Vec<CommitFacts>) -> RoundFacts {
    RoundFacts {
        files: commits.iter().flat_map(|commit| commit.files.clone()).collect(),
        commits,
        ..RoundFacts::default()
    }
}

// Rule: a commit that changes production code needs a `RED:` commit with test lines among its ancestors in the round.
#[test]
fn code_after_a_red_commit_with_test_lines_is_no_issue() {
    let facts = of_commits(vec![
        commit(
            '1',
            "0",
            "RED: the case",
            vec![added("tests/a.rs", 4), modified("src/lib.rs", 1, 0)],
        ),
        commit('2', "1", "GREEN: the code", vec![modified("src/lib.rs", 5, 1)]),
    ]);

    assert_eq!(found(&facts), []);
}

#[test]
fn code_before_the_red_commit_is_an_issue_for_the_team_that_names_the_code_commit() {
    let facts = of_commits(vec![
        commit('1', "0", "Add the code", vec![modified("src/lib.rs", 5, 1)]),
        commit('2', "1", "RED: the case", vec![added("tests/a.rs", 4)]),
    ]);

    let issues = found(&facts);

    assert_eq!(issues, [Issue::CodeBeforeRed { commit: id('1') }]);
    assert_eq!(issues[0].judge(), Judge::Team);
    assert_eq!(issues[0].subject(), Subject::CodeBeforeRed);
    assert_eq!(issues[0].kind(), IssueKind::CodeBeforeRed);
    assert_eq!(issues[0].allowed_beforehand(&[]), None);
}

#[test]
fn the_first_of_several_code_commits_before_the_red_commit_is_named() {
    let facts = of_commits(vec![
        commit('1', "0", "Add the code", vec![modified("src/a.rs", 5, 1)]),
        commit('2', "1", "More code", vec![modified("src/b.rs", 2, 0)]),
        commit('3', "2", "RED: the case", vec![added("tests/a.rs", 4)]),
    ]);

    assert_eq!(found(&facts), [Issue::CodeBeforeRed { commit: id('1') }]);
}

#[test]
fn code_and_tests_in_one_commit_that_is_not_red_is_an_issue() {
    let facts = of_commits(vec![commit(
        '1',
        "0",
        "Add the code and its test",
        vec![modified("src/lib.rs", 5, 1), added("tests/a.rs", 4)],
    )]);

    assert_eq!(found(&facts), [Issue::CodeBeforeRed { commit: id('1') }]);
}

#[test]
fn a_red_commit_that_touches_no_test_file_does_not_make_the_code_after_it_red() {
    let facts = of_commits(vec![
        commit('1', "0", "RED: a note", vec![added("docs/notes.md", 4)]),
        commit('2', "1", "Add the code", vec![modified("src/lib.rs", 5, 1)]),
        commit('3', "2", "Add the test", vec![added("tests/a.rs", 4)]),
    ]);

    assert_eq!(found(&facts), [Issue::CodeBeforeRed { commit: id('2') }]);
}

#[test]
fn a_red_commit_that_only_removes_test_lines_does_not_make_the_code_after_it_red() {
    let facts = of_commits(vec![
        commit('1', "0", "RED: the case", vec![modified("tests/a.rs", 0, 2)]),
        commit('2', "1", "Add the code", vec![modified("src/lib.rs", 5, 1)]),
        commit('3', "2", "Add the test", vec![added("tests/b.rs", 4)]),
    ]);

    // Taking lines out of the test file is an issue of its own, found before the other.
    assert_eq!(
        found(&facts),
        [
            Issue::TestChanged {
                path: path("tests/a.rs"),
                how: TestChange::Edited { removed: 2 }
            },
            Issue::CodeBeforeRed { commit: id('2') }
        ]
    );
}

#[test]
fn a_red_commit_with_a_stub_of_production_code_is_not_the_code_before_red() {
    let facts = of_commits(vec![commit(
        '1',
        "0",
        "RED: the case and its stub",
        vec![added("tests/a.rs", 4), modified("src/lib.rs", 3, 0)],
    )]);

    assert_eq!(found(&facts), []);
}

// Rule: the ancestors are those of the commit's history, so that a member branch is judged by its own commits.
#[test]
fn a_merge_of_a_member_branch_that_is_red_then_code_into_a_lead_branch_with_a_version_commit_is_no_issue() {
    let mut merge = commit('4', "32", "Merge the member branch", vec![]);
    merge.merge_files = vec![vec![added("tests/a.rs", 4)], vec![modified("src/lib.rs", 5, 1)]];
    let facts = of_commits(vec![
        commit('1', "0", "RED: the case", vec![added("tests/a.rs", 4)]),
        commit('2', "1", "GREEN: the code", vec![modified("src/lib.rs", 5, 1)]),
        commit(
            '3',
            "0",
            "Raise the version",
            vec![modified("crates/a/Cargo.toml", 1, 1)],
        ),
        merge,
    ]);

    assert_eq!(found(&facts), []);
}

#[test]
fn code_on_a_branch_that_a_red_commit_of_another_branch_does_not_precede_is_an_issue_whatever_the_order() {
    let facts = of_commits(vec![
        commit('1', "0", "RED: the case", vec![added("tests/a.rs", 4)]),
        commit('2', "0", "Add the code", vec![modified("src/lib.rs", 5, 1)]),
        commit('3', "12", "Merge the branches", vec![]),
    ]);

    assert_eq!(found(&facts), [Issue::CodeBeforeRed { commit: id('2') }]);
}

#[test]
fn code_after_a_merge_that_brings_a_red_commit_is_no_issue() {
    let facts = of_commits(vec![
        commit('1', "0", "RED: the case", vec![added("tests/a.rs", 4)]),
        commit(
            '2',
            "0",
            "Raise the version",
            vec![modified("crates/a/Cargo.toml", 1, 1)],
        ),
        commit('3', "12", "Merge the branches", vec![]),
        commit('4', "3", "GREEN: the code", vec![modified("src/lib.rs", 5, 1)]),
    ]);

    assert_eq!(found(&facts), []);
}

#[test]
fn a_merge_commit_is_not_a_change_of_code_even_when_its_resolution_touches_code() {
    let mut merge = commit('3', "12", "Merge the branches", vec![]);
    merge.merge_files = vec![vec![modified("src/lib.rs", 1, 0)], vec![modified("src/lib.rs", 2, 0)]];
    let facts = of_commits(vec![
        commit('1', "0", "RED: the case", vec![added("tests/a.rs", 4)]),
        commit(
            '2',
            "0",
            "Raise the version",
            vec![modified("crates/a/Cargo.toml", 1, 1)],
        ),
        merge,
    ]);

    assert_eq!(found(&facts), []);
}

// Rule: a commit that says `Test-First: not possible — <reason>` excuses the round.
#[test]
fn a_commit_that_says_why_a_test_first_was_not_possible_excuses_code_before_red() {
    let facts = of_commits(vec![
        commit('1', "0", "Add the code", vec![modified("src/lib.rs", 5, 1)]),
        commit('2', "1", "RED: the case", vec![added("tests/a.rs", 4)]),
        with_body(
            commit('3', "2", "Layout", vec![]),
            "Test-First: not possible — layout only",
        ),
    ]);

    assert_eq!(found(&facts), []);
}

// Rule: code that was pushed before its `RED:` commit was added is not judged again once a `RED:` commit with test lines
// comes after it; the same code, not pushed, is still an issue.
#[test]
fn pushed_code_with_a_red_commit_after_it_is_no_issue() {
    let facts = of_commits(vec![
        commit('1', "0", "Add the code", vec![modified("src/lib.rs", 5, 1)]),
        commit('2', "1", "RED: the case", vec![added("tests/a.rs", 4)]),
    ]);

    assert_eq!(found_pushed(&facts, &id('1')), []);
}

#[test]
fn unpushed_code_with_a_red_commit_after_it_is_an_issue() {
    let facts = of_commits(vec![
        commit('1', "0", "Add the code", vec![modified("src/lib.rs", 5, 1)]),
        commit('2', "1", "RED: the case", vec![added("tests/a.rs", 4)]),
    ]);

    assert_eq!(found(&facts), [Issue::CodeBeforeRed { commit: id('1') }]);
}

#[test]
fn pushed_code_with_a_red_commit_after_it_that_adds_no_test_lines_is_an_issue() {
    let facts = of_commits(vec![
        commit('1', "0", "Add the code", vec![modified("src/lib.rs", 5, 1)]),
        commit('2', "1", "RED: a note", vec![added("docs/notes.md", 4)]),
        commit('3', "2", "Add the test", vec![added("tests/a.rs", 4)]),
    ]);

    assert_eq!(
        found_pushed(&facts, &id('1')),
        [Issue::CodeBeforeRed { commit: id('1') }]
    );
}

#[test]
fn pushed_code_followed_by_more_code_without_red_names_the_first_pushed_commit() {
    let facts = of_commits(vec![
        commit('1', "0", "Add the code", vec![modified("src/a.rs", 5, 1)]),
        commit('2', "1", "More code", vec![modified("src/b.rs", 2, 0)]),
        commit('3', "2", "Add the test", vec![added("tests/a.rs", 4)]),
    ]);

    assert_eq!(
        found_pushed(&facts, &id('1')),
        [Issue::CodeBeforeRed { commit: id('1') }]
    );
}

#[test]
fn code_added_after_a_pushed_red_commit_is_no_issue() {
    let facts = of_commits(vec![
        commit('1', "0", "RED: the case", vec![added("tests/a.rs", 4)]),
        commit('2', "1", "Add the code", vec![modified("src/lib.rs", 5, 1)]),
    ]);

    assert_eq!(found_pushed(&facts, &id('1')), []);
}

// Rule: only the commits that are the pushed head or its ancestors are pushed: code added after the pushed head is not.
#[test]
fn unpushed_code_after_the_pushed_head_is_an_issue_even_when_a_red_commit_follows_it() {
    let facts = of_commits(vec![
        commit('1', "0", "Add the code", vec![modified("src/a.rs", 5, 1)]),
        commit('2', "1", "More code", vec![modified("src/b.rs", 2, 0)]),
        commit('3', "2", "RED: the case", vec![added("tests/a.rs", 4)]),
    ]);

    assert_eq!(
        found_pushed(&facts, &id('1')),
        [Issue::CodeBeforeRed { commit: id('2') }]
    );
}

// Rule: a `RED:` commit covers only the code that is among its ancestors: one on a sibling branch covers nothing else.
#[test]
fn pushed_code_that_a_red_commit_of_a_sibling_branch_does_not_follow_is_an_issue() {
    let facts = of_commits(vec![
        commit('1', "0", "Add the code", vec![modified("src/a.rs", 5, 1)]),
        commit('2', "0", "RED: the case", vec![added("tests/a.rs", 4)]),
        commit('3', "12", "Merge", vec![]),
    ]);

    assert_eq!(
        found_pushed(&facts, &id('3')),
        [Issue::CodeBeforeRed { commit: id('1') }]
    );
}

// Rule: a round without test lines is `NoTests`, not both.
#[test]
fn a_round_with_no_test_lines_is_no_tests_and_not_code_before_red() {
    let facts = of_commits(vec![commit(
        '1',
        "0",
        "Add the code",
        vec![modified("src/lib.rs", 5, 1)],
    )]);

    assert_eq!(found(&facts), [Issue::NoTests]);
}

// Rule: only a commit that changes production code can be code before RED.
#[test]
fn commits_of_tests_or_of_files_that_are_no_code_before_the_red_commit_are_no_issue() {
    let facts = of_commits(vec![
        commit('1', "0", "Add a helper", vec![modified("tests/helper.rs", 3, 0)]),
        commit(
            '2',
            "1",
            "Raise the version",
            vec![modified("WhatsNew.md", 3, 0), modified("Cargo.toml", 1, 1)],
        ),
        commit('3', "2", "RED: the case", vec![added("tests/a.rs", 4)]),
        commit('4', "3", "GREEN: the code", vec![modified("src/lib.rs", 5, 1)]),
    ]);

    assert_eq!(found(&facts), []);
}

#[test]
fn an_allowed_code_before_red_is_no_issue() {
    let facts = of_commits(vec![commit(
        '1',
        "0",
        "Add the code and its test",
        vec![modified("src/lib.rs", 5, 1), added("tests/a.rs", 4)],
    )]);

    assert_eq!(assess(&rules(), &facts, &[Subject::CodeBeforeRed]), []);
}

#[test]
fn code_before_red_is_reported_after_the_missing_tests_rule_and_before_the_markers() {
    let mut facts = of_commits(vec![
        commit('1', "0", "Add the code", vec![modified("src/lib.rs", 5, 1)]),
        commit('2', "1", "RED: the case", vec![added("tests/a.rs", 4)]),
    ]);
    facts.added = vec![line("src/lib.rs", 2, "#[allow(dead_code)]")];

    let kinds: Vec<IssueKind> = found(&facts).iter().map(Issue::kind).collect();

    assert_eq!(
        kinds,
        [IssueKind::CodeBeforeRed, IssueKind::Marker(Marker::SuppressesLint)]
    );
}

#[test]
fn the_subject_of_code_before_red_is_written_as_a_word_and_read_back() {
    let subjects = [Subject::NoTests, Subject::CodeBeforeRed];

    let json = serde_json::to_string(&subjects).unwrap();

    assert_eq!(json, r#"["no_tests","code_before_red"]"#);
    assert_eq!(serde_json::from_str::<Vec<Subject>>(&json).unwrap(), subjects);
}

// ---- inline #[cfg(test)] modules -------------------------------------------------------------------------------------

#[test]
fn red_commit_with_inline_tests_only_has_no_missing_tests_or_code_before_red() {
    let mut facts = of_commits(vec![
        commit('1', "0", "RED: inline test for a", vec![modified("src/a.rs", 8, 0)]),
        commit('2', "1", "GREEN: implement a", vec![modified("src/a.rs", 5, 1)]),
    ]);
    facts.inline_tests = vec![InlineTest {
        commit: id('1'),
        path: path("src/a.rs"),
    }];

    assert_eq!(found(&facts), []);
}

#[test]
fn red_commit_with_inline_tests_is_red_even_when_test_file_comes_later() {
    let mut facts = of_commits(vec![
        commit('1', "0", "RED: inline test for a", vec![modified("src/a.rs", 8, 0)]),
        commit(
            '2',
            "1",
            "GREEN: implement a",
            vec![modified("src/a.rs", 5, 1), added("tests/extra.rs", 4)],
        ),
    ]);
    facts.inline_tests = vec![InlineTest {
        commit: id('1'),
        path: path("src/a.rs"),
    }];

    assert_eq!(found(&facts), []);
}

#[test]
fn red_commit_without_inline_tests_or_test_files_still_reports_no_tests() {
    let facts = of_commits(vec![
        commit('1', "0", "RED: inline test for a", vec![modified("src/a.rs", 8, 0)]),
        commit('2', "1", "GREEN: implement a", vec![modified("src/a.rs", 5, 1)]),
    ]);

    assert_eq!(found(&facts), [Issue::NoTests]);
}

#[test]
fn non_red_commit_with_inline_test_entry_is_still_code_before_red() {
    let mut facts = of_commits(vec![
        commit('1', "0", "Add x", vec![modified("src/a.rs", 8, 0)]),
        commit('2', "1", "RED: test x", vec![added("tests/a.rs", 4)]),
    ]);
    facts.inline_tests = vec![InlineTest {
        commit: id('1'),
        path: path("src/a.rs"),
    }];

    assert_eq!(found(&facts), [Issue::CodeBeforeRed { commit: id('1') }]);
}

// Rule: the census adds one issue for each test of the base that the tip lost, naming it; only the human may allow it.
#[test]
fn every_test_of_the_base_the_tip_lost_is_an_issue_naming_it() {
    let names = [
        "census::tests::a_record_is_kept".to_owned(),
        "census::tests::another_is_kept".to_owned(),
    ];

    let issues = removed_test_issues(&names);

    assert_eq!(
        issues,
        [
            Issue::RemovedTest { name: names[0].clone() },
            Issue::RemovedTest { name: names[1].clone() },
        ]
    );
    for issue in &issues {
        assert_eq!(issue.judge(), Judge::Human);
        assert_eq!(issue.kind(), IssueKind::RemovedTest);
    }
    assert_eq!(issues[0].subject(), Subject::RemovedTest { name: names[0].clone() });
    assert_eq!(removed_test_issues(&[]), []);
}

// Rule: an `Allow:` line that matches a removed test's name covers it, exactly as it covers a changed test file.
#[test]
fn an_allowance_matching_a_removed_tests_name_covers_it() {
    let allowances = [
        crate::task_allowance::TaskAllowance::parse("census::tests::*").unwrap(),
        crate::task_allowance::TaskAllowance::parse("gate::*").unwrap(),
    ];

    let covered = Issue::RemovedTest {
        name: "census::tests::a_record_is_kept".to_owned(),
    };
    let elsewhere = Issue::RemovedTest {
        name: "gate::tests::a_record_is_kept".to_owned(),
    };
    let unrelated = Issue::RemovedTest {
        name: "other::tests::a_record_is_kept".to_owned(),
    };

    assert_eq!(covered.allowed_beforehand(&allowances), allowances.first());
    assert_eq!(elsewhere.allowed_beforehand(&allowances), allowances.get(1));
    assert_eq!(unrelated.allowed_beforehand(&allowances), None);
}

// Rule: a removed test is listed by its binary and its name, both quoted; an `Allow:` line names the test by its path.
#[test]
fn an_allowance_names_a_removed_test_of_a_binary_by_its_path() {
    let allowances = [crate::task_allowance::TaskAllowance::parse("census::tests::*").unwrap()];
    let listed = Issue::RemovedTest {
        name: r#""agent::bin/agent"::"census::tests::a_record_is_kept""#.to_owned(),
    };

    assert_eq!(listed.allowed_beforehand(&allowances), allowances.first());
}

// Rule: a removed-test subject is written and read back with its name.
#[test]
fn a_removed_test_subject_is_written_as_json_and_read_back() {
    let subject = Subject::RemovedTest {
        name: "census::tests::a_record_is_kept".to_owned(),
    };

    let json = serde_json::to_string(&subject).unwrap();

    assert_eq!(json, r#"{"removed_test":{"name":"census::tests::a_record_is_kept"}}"#);
    assert_eq!(serde_json::from_str::<Subject>(&json).unwrap(), subject);
}

// Rule: a test that ends its process passes without checking anything: an exit call in a test file is an issue for the
// team, and the same call in production code is not one.
#[test]
fn an_exit_call_in_a_test_file_is_an_issue_for_the_team() {
    let facts = marked(&[], vec![line("tests/new.rs", 5, "    std::process::exit(0);")], "");

    assert_eq!(
        found(&facts),
        [Issue::Marker {
            path: path("tests/new.rs"),
            marker: Marker::ExitsTheProcess,
            line: 5,
            count: 1
        }]
    );
}

#[test]
fn an_exit_call_in_production_code_is_no_issue() {
    let facts = marked(
        &["src/lib.rs"],
        vec![line("src/lib.rs", 5, "std::process::exit(0);")],
        "",
    );

    assert_eq!(found(&facts), Vec::<Issue>::new());
}

// Rule: a build script runs code at build time that no test judges, so a changed build script is an issue, and so is an
// exit call in it; the description names it to allow it.
#[test]
fn an_exit_call_in_a_build_script_is_an_issue_next_to_the_script_itself() {
    let facts = marked(&["build.rs"], vec![line("build.rs", 2, "std::process::exit(0);")], "");

    assert_eq!(
        found(&facts),
        [
            Issue::Marker {
                path: path("build.rs"),
                marker: Marker::ExitsTheProcess,
                line: 2,
                count: 1
            },
            Issue::Marker {
                path: path("build.rs"),
                marker: Marker::BuildScript,
                line: 1,
                count: 1
            },
        ]
    );
}

#[test]
fn a_changed_build_script_is_an_issue_even_without_an_added_line() {
    let facts = marked(&["crates/x/build.rs"], vec![], "");

    assert_eq!(
        found(&facts),
        [Issue::Marker {
            path: path("crates/x/build.rs"),
            marker: Marker::BuildScript,
            line: 1,
            count: 1
        }]
    );
}

#[test]
fn a_build_script_named_by_the_description_is_no_issue() {
    let facts = marked(
        &["build.rs"],
        vec![line("build.rs", 2, "std::process::exit(0);")],
        "The build script `build.rs` generates the protocol tables.",
    );

    assert_eq!(found(&facts), Vec::<Issue>::new());
}

// Rule: a manifest that adds a build script or a proc macro is an issue; its description names it to allow it.
#[test]
fn a_manifest_that_adds_a_build_script_or_a_proc_macro_is_an_issue() {
    let facts = marked(
        &["Cargo.toml"],
        vec![
            line("Cargo.toml", 12, "[build-dependencies]"),
            line("Cargo.toml", 20, "proc-macro = true"),
        ],
        "",
    );

    assert_eq!(
        found(&facts),
        [Issue::Marker {
            path: path("Cargo.toml"),
            marker: Marker::BuildScript,
            line: 12,
            count: 2
        }]
    );
}

// Rule: a `cfg` other than `test` on a test module hides its tests; the team fixes it unless the description names the
// file.
#[test]
fn a_cfg_that_hides_a_test_module_is_an_issue_for_the_team() {
    let facts = marked(
        &["src/lib.rs"],
        vec![
            line("src/lib.rs", 10, "#[cfg(all(test, any()))]"),
            line("src/lib.rs", 11, "mod tests;"),
        ],
        "",
    );

    assert_eq!(
        found(&facts),
        [Issue::Marker {
            path: path("src/lib.rs"),
            marker: Marker::HidesTests,
            line: 10,
            count: 1
        }]
    );
}

#[test]
fn merge_own_empty_does_not_blame_main_for_a_frozen_test_edit() {
    let mut merge = merging(
        commit('3', "12", "Merge main", vec![]),
        vec![vec![modified("tests/a.rs", 1, 1)], vec![modified("tests/a.rs", 1, 1)]],
    );
    merge.merge_own = Some(vec![]);
    let mut facts = history(vec![
        commit('1', "", "RED: freeze a", vec![added("tests/a.rs", 10)]),
        commit('2', "", "Main changes", vec![modified("tests/a.rs", 1, 1)]),
        merge,
    ]);
    facts.files = vec![added("tests/a.rs", 10)];

    assert_eq!(found(&facts), vec![]);
}

#[test]
fn subject_text_names_every_kind_as_status_does() {
    assert_eq!(Subject::Path(path("tests/a.rs")).text(), "`tests/a.rs`");
    assert_eq!(
        Subject::RemovedTest {
            name: "tests::a".to_owned()
        }
        .text(),
        "the test `tests::a`"
    );
    assert_eq!(Subject::NoTests.text(), "no tests for the code the round changes");
    assert_eq!(
        Subject::CodeBeforeRed.text(),
        "code before the `RED:` commit with its test"
    );
    assert_eq!(
        Subject::Commit {
            commit: id('a'),
            path: path("tests/a.rs"),
        }
        .text(),
        "commit aaaaaaa in `tests/a.rs`"
    );
}

#[test]
fn merge_own_removals_edit_a_frozen_test_through_either_parent() {
    for parents in ["12", "21"] {
        let mut merge = merging(
            commit('3', parents, "Resolve main", vec![]),
            vec![vec![modified("tests/a.rs", 7, 5)], vec![modified("tests/a.rs", 8, 6)]],
        );
        merge.merge_own = Some(vec![modified("tests/a.rs", 0, 1)]);
        let mut facts = history(vec![
            commit('1', "", "RED: freeze a", vec![added("tests/a.rs", 10)]),
            commit('2', "", "Main changes", vec![modified("tests/a.rs", 1, 1)]),
            merge,
        ]);
        facts.files = vec![added("tests/a.rs", 9)];

        assert_eq!(
            found(&facts),
            vec![Issue::RedTestEdited {
                path: path("tests/a.rs"),
                red: id('1'),
                edit: id('3')
            }],
            "parents {parents}"
        );
    }
}
