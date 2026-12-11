//! The texts of the checks and what the answers of the human mean.

use std::num::NonZeroU32;
use std::path::Path;

use agent_core::config::Language;
use agent_core::decide::checks::markers::Marker;
use agent_core::decide::checks::{Issue, Subject, TestChange, Touch};
use agent_core::decide::round::AskReason;
use agent_core::questions::Verdict;
use agent_core::repo_path::RepoPath;
use agent_core::state::{CommitId, PrNumber};

use super::*;

async fn texts() -> ChecksPrompts {
    ChecksPrompts::load(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts"),
        &Language::default(),
    )
    .await
    .unwrap()
}

fn path(text: &str) -> RepoPath {
    text.parse().unwrap()
}

/// A commit ID of forty copies of `digit`.
fn id(digit: char) -> CommitId {
    digit.to_string().repeat(40).parse().unwrap()
}

fn pr(number: u32) -> PrNumber {
    PrNumber::new(NonZeroU32::new(number).unwrap())
}

fn number(n: u32) -> NonZeroU32 {
    NonZeroU32::new(n).unwrap()
}

fn file(text: &str) -> Subject {
    Subject::Path(path(text))
}

fn team() -> TeamId {
    "team-20261113-100000-ab12".parse().unwrap()
}

fn task() -> TaskId {
    "task-20261113-100000-cd34".parse().unwrap()
}

fn edited(name: &str, removed: u32) -> Issue {
    Issue::TestChanged {
        path: path(name),
        how: TestChange::Edited { removed },
    }
}

fn marker(name: &str, marker: Marker) -> Issue {
    Issue::Marker {
        path: path(name),
        marker,
        line: 7,
        count: 2,
    }
}

// ---- reasons ------------------------------------------------------------------------------------------------------

// Rule: the reason of an issue names what it is about — the file, the commits, the numbers — and what to do about it.
#[tokio::test]
async fn the_reason_of_each_kind_of_issue_names_what_it_is_about() {
    let texts = texts().await;
    let cases = [
        (
            Issue::TestChanged {
                path: path("tests/a.rs"),
                how: TestChange::Deleted,
            },
            vec!["`tests/a.rs`", "deletes"],
        ),
        (
            Issue::TestChanged {
                path: path("tests/a.rs"),
                how: TestChange::Renamed { to: path("tests/b.rs") },
            },
            vec!["`tests/a.rs`", "`tests/b.rs`", "renames"],
        ),
        (edited("tests/a.rs", 3), vec!["`tests/a.rs`", "3 line(s)"]),
        (
            Issue::TestChanged {
                path: path("tests/a.bin"),
                how: TestChange::EditedBinary,
            },
            vec!["`tests/a.bin`", "not text"],
        ),
        (
            Issue::ProtectedChanged {
                path: path("AGENTS.md"),
                change: Touch::Renamed,
            },
            vec!["`AGENTS.md`", "renamed it"],
        ),
        (
            Issue::RedTestEdited {
                path: path("tests/a.rs"),
                red: id('1'),
                edit: id('2'),
            },
            vec!["`tests/a.rs`", "1111111", "2222222", "TEST-FIX:"],
        ),
        (Issue::NoTests, vec!["Test-First: not possible"]),
        (
            marker("src/a.rs", Marker::SkipsTest),
            vec!["`src/a.rs`", "2 added line(s)", "line 7", "skip a test"],
        ),
        (
            marker("src/a.rs", Marker::SuppressesLint),
            vec!["`src/a.rs`", "suppress a lint"],
        ),
        (
            marker("src/a.rs", Marker::ChecksUnderTest),
            vec!["`src/a.rs`", "under test"],
        ),
    ];
    for (issue, needles) in cases {
        let text = reason(&texts, &issue).unwrap();

        for needle in needles {
            assert!(text.contains(needle), "{issue:?} lacks {needle:?}: {text}");
        }
        assert!(!text.contains("{{"), "{issue:?}: {text}");
    }
}

// Rule: a test file whose mode alone changed is told as such: its lines are the same, and only the human may allow it.
#[tokio::test]
async fn the_reason_of_a_test_file_whose_mode_changed_names_the_file_and_its_mode() {
    let texts = texts().await;

    let text = reason(
        &texts,
        &Issue::TestChanged {
            path: path("tests/run.sh"),
            how: TestChange::ModeChanged,
        },
    )
    .unwrap();

    for needle in ["`tests/run.sh`", "mode", "only the human"] {
        assert!(text.contains(needle), "lacks {needle:?}: {text}");
    }
    assert!(!text.contains("not text"), "{text}");
}

#[tokio::test]
async fn a_protected_file_is_told_as_added_modified_deleted_or_renamed() {
    let texts = texts().await;

    for (touch, word) in [
        (Touch::Added, "added it"),
        (Touch::Modified, "modified it"),
        (Touch::Deleted, "deleted it"),
        (Touch::Renamed, "renamed it"),
    ] {
        let text = reason(
            &texts,
            &Issue::ProtectedChanged {
                path: path("Makefile"),
                change: touch,
            },
        )
        .unwrap();

        assert!(text.contains(word), "{word}: {text}");
    }
}

// ---- the message to the team --------------------------------------------------------------------------------------

#[tokio::test]
async fn the_team_is_told_the_pull_request_the_pass_and_every_reason() {
    let texts = texts().await;
    let issues = [Issue::NoTests, marker("src/a.rs", Marker::SkipsTest)];

    let message = team_message(&texts, pr(7), number(2), 3, &issues, &[]).unwrap();

    assert!(message.contains("pull request #7"), "{message}");
    assert!(message.contains("check 2"), "{message}");
    assert!(message.contains("3 such returns"), "{message}");
    for issue in &issues {
        assert!(message.contains(&reason(&texts, issue).unwrap()), "{message}");
    }
    assert!(!message.contains("refused"), "{message}");
    assert!(!message.contains("{{"), "{message}");
}

#[tokio::test]
async fn what_the_human_refused_is_told_to_the_team_with_each_subject() {
    let texts = texts().await;

    let message = team_message(
        &texts,
        pr(7),
        number(1),
        2,
        &[edited("tests/a.rs", 1)],
        &[file("tests/a.rs"), Subject::NoTests],
    )
    .unwrap();

    assert!(message.contains("refused to allow"), "{message}");
    assert!(message.contains("- `tests/a.rs`"), "{message}");
    assert!(message.contains("without a test of its own"), "{message}");
}

// ---- the questions ------------------------------------------------------------------------------------------------

#[tokio::test]
async fn a_question_is_asked_for_each_subject_in_the_order_the_issues_name_them() {
    let texts = texts().await;
    let issues = [
        edited("tests/b.rs", 1),
        Issue::NoTests,
        Issue::ProtectedChanged {
            path: path("AGENTS.md"),
            change: Touch::Modified,
        },
    ];

    let asked = questions(&texts, &team(), &task(), &issues, AskReason::OnlyTheHumanMayAllow, 0).unwrap();

    assert_eq!(
        asked.subjects,
        [file("tests/b.rs"), Subject::NoTests, file("AGENTS.md")]
    );
    let entries = asked.file.entries();
    assert_eq!(entries.len(), 3);
    for (position, entry) in entries.iter().enumerate() {
        assert_eq!(entry.number().get() as usize, position + 1);
        assert!(entry.verdict().is_none());
    }
    assert!(entries[0].title().contains("`tests/b.rs`"), "{}", entries[0].title());
    assert!(entries[1].title().contains("production code"), "{}", entries[1].title());
    assert!(entries[2].title().contains("`AGENTS.md`"), "{}", entries[2].title());
}

#[tokio::test]
async fn a_question_holds_the_reasons_for_its_subject_and_the_words_that_answer_it() {
    let texts = texts().await;
    let issue = edited("tests/a.rs", 4);

    let asked = questions(
        &texts,
        &team(),
        &task(),
        std::slice::from_ref(&issue),
        AskReason::OnlyTheHumanMayAllow,
        0,
    )
    .unwrap();

    let entry = &asked.file.entries()[0];
    assert!(
        entry.body().contains(&reason(&texts, &issue).unwrap()),
        "{}",
        entry.body()
    );
    assert!(entry.body().contains(&format!("`{ALLOW_WORD}`")), "{}", entry.body());
    assert!(entry.body().contains(&format!("`{REFUSE_WORD}`")), "{}", entry.body());
    assert!(entry.recommendation().unwrap().contains(REFUSE_WORD));
    assert_eq!(asked.file.missing_recommendations(), []);
}

#[tokio::test]
async fn several_kinds_in_one_file_are_separate_questions_with_all_their_reasons() {
    let texts = texts().await;
    let issues = [
        marker("src/a.rs", Marker::SkipsTest),
        marker("src/a.rs", Marker::SuppressesLint),
    ];

    let asked = questions(&texts, &team(), &task(), &issues, AskReason::PassesUsed, 2).unwrap();

    assert_eq!(asked.subjects, [file("src/a.rs")]);
    assert_eq!(asked.file.entries().len(), 2);
    for (entry, issue) in asked.file.entries().iter().zip(&issues) {
        let body = entry.body();
        assert!(body.contains(&reason(&texts, issue).unwrap()), "{body}");
    }
}

#[tokio::test]
async fn the_human_is_told_why_they_are_asked() {
    let texts = texts().await;
    let issues = [edited("tests/a.rs", 1)];

    let only = questions(&texts, &team(), &task(), &issues, AskReason::OnlyTheHumanMayAllow, 0).unwrap();
    let used = questions(&texts, &team(), &task(), &issues, AskReason::PassesUsed, 2).unwrap();

    assert!(only.file.entries()[0].body().contains("Only you may allow"));
    assert!(used.file.entries()[0].body().contains("2 time(s)"));
    assert!(!used.file.entries()[0].body().contains("Only you may allow"));
}

#[tokio::test]
async fn the_questions_file_names_the_team_and_the_task_and_reads_back_as_it_is_written() {
    let texts = texts().await;

    let asked = questions(
        &texts,
        &team(),
        &task(),
        &[Issue::NoTests, edited("tests/a.rs", 1)],
        AskReason::PassesUsed,
        1,
    )
    .unwrap();

    let title = asked.file.title().unwrap().to_owned();
    assert!(
        title.contains(team().as_str()) && title.contains(task().as_str()),
        "{title}"
    );
    let rendered = asked.file.render();
    assert_eq!(
        agent_core::questions::QuestionsFile::parse(&rendered).unwrap(),
        asked.file
    );
}

// ---- what an answer means -----------------------------------------------------------------------------------------

fn file_answered(subjects: &[Subject], verdicts: &[Option<&str>]) -> QuestionsFile {
    let entries = (1..=subjects.len())
        .map(|n| {
            agent_core::questions::Entry::new(number(u32::try_from(n).unwrap()), &format!("question {n}")).unwrap()
        })
        .collect();
    let mut file = QuestionsFile::new("Questions", entries).unwrap();
    for (position, verdict) in verdicts.iter().enumerate() {
        let verdict = verdict.map(|text| Verdict::from_text(text).unwrap().unwrap());
        file.set_verdict(number(u32::try_from(position).unwrap() + 1), verdict)
            .unwrap();
    }
    file
}

// Rule: only an explicit word of the human allows; anything else, `ok` and no answer included, refuses.
#[test]
fn only_the_word_allow_allows_what_a_question_names() {
    let subjects = [
        file("a.rs"),
        file("b.rs"),
        file("c.rs"),
        file("d.rs"),
        file("e.rs"),
        file("f.rs"),
        file("g.rs"),
    ];
    let file = file_answered(
        &subjects,
        &[
            Some("allow"),
            Some("ALLOW it, the test was wrong"),
            Some("Allow."),
            Some("refuse"),
            Some("ok"),
            Some("not yet, no"),
            Some("disallow"),
        ],
    );

    let decided = decisions(&subjects, &file);

    assert_eq!(
        decided.allowed,
        [file_subject("a.rs"), file_subject("b.rs"), file_subject("c.rs")]
    );
    assert_eq!(
        decided.refused,
        [
            file_subject("d.rs"),
            file_subject("e.rs"),
            file_subject("f.rs"),
            file_subject("g.rs")
        ]
    );
}

fn file_subject(text: &str) -> Subject {
    file(text)
}

#[test]
fn a_question_without_a_verdict_or_missing_from_the_file_is_refused() {
    let subjects = [file("a.rs"), file("b.rs"), file("c.rs")];
    // the file has two questions: the first is answered, the second is not, the third is gone
    let file = file_answered(&subjects[..2], &[Some("allow"), None]);

    let decided = decisions(&subjects, &file);

    assert_eq!(decided.allowed, [file_subject("a.rs")]);
    assert_eq!(decided.refused, [file_subject("b.rs"), file_subject("c.rs")]);
}

#[test]
fn a_question_of_the_file_that_names_no_subject_is_ignored() {
    let subjects = [file("a.rs")];
    let file = file_answered(
        &[file_subject("a.rs"), file_subject("b.rs")],
        &[Some("allow"), Some("allow")],
    );

    assert_eq!(decisions(&subjects, &file).allowed, [file_subject("a.rs")]);
}

/// A questions file with the questions `numbers`, in that order, each answered with its verdict.
fn file_numbered(answers: &[(u32, &str)]) -> QuestionsFile {
    let entries = answers
        .iter()
        .map(|(n, _)| agent_core::questions::Entry::new(number(*n), &format!("question {n}")).unwrap())
        .collect();
    let mut file = QuestionsFile::new("Questions", entries).unwrap();
    for (n, verdict) in answers {
        file.set_verdict(number(*n), Some(Verdict::from_text(verdict).unwrap().unwrap()))
            .unwrap();
    }
    file
}

// Rule: the answer to a subject is the verdict of the question with its number, wherever the question is in the file: a
// question the lead or the human removed passes its permission to no other subject.
#[test]
fn a_removed_question_is_refused_and_passes_its_permission_to_no_other_subject() {
    let subjects = [file("a.rs"), file("b.rs")];
    let file = file_numbered(&[(2, "allow")]);

    let decided = decisions(&subjects, &file);

    assert_eq!(decided.allowed, [file_subject("b.rs")]);
    assert_eq!(decided.refused, [file_subject("a.rs")]);
}

#[test]
fn questions_in_another_order_are_matched_by_their_numbers() {
    let subjects = [file("a.rs"), file("b.rs")];
    let file = file_numbered(&[(2, "allow"), (1, "refuse")]);

    let decided = decisions(&subjects, &file);

    assert_eq!(decided.allowed, [file_subject("b.rs")]);
    assert_eq!(decided.refused, [file_subject("a.rs")]);
}

#[test]
fn the_lack_of_tests_is_allowed_like_a_file() {
    let subjects = [Subject::NoTests];
    let file = file_answered(&subjects, &[Some("allow")]);

    assert_eq!(decisions(&subjects, &file).allowed, [Subject::NoTests]);
}

// ---- what the lead is told ----------------------------------------------------------------------------------------

#[tokio::test]
async fn the_lead_is_told_which_file_holds_the_questions_and_to_end_with_questions() {
    let texts = texts().await;

    let text = relay(&texts, &task(), number(3), Path::new("/home/tasks/questions-3.md")).unwrap();

    assert!(text.contains("`/home/tasks/questions-3.md`"), "{text}");
    assert!(text.contains("questions number 3"), "{text}");
    assert!(text.contains(task().as_str()), "{text}");
    assert!(text.contains("STATUS: QUESTIONS"), "{text}");
}

#[tokio::test]
async fn the_lead_is_told_after_the_answers_to_end_with_done() {
    let texts = texts().await;

    let text = answered(&texts).unwrap();

    assert!(text.contains("STATUS: DONE"), "{text}");
}

// ---- what the team wrote in the description -------------------------------------------------------------------------

// Rule: the lines the harness wrote are not the team's: what is left is what somebody added.
#[test]
fn what_the_harness_wrote_in_a_description_is_not_what_the_team_wrote() {
    let harness = "Work of the team.\n\n## 1.1 — The item\n\nChange src/lib.rs.\n\n## Reviews\n";
    let description = "Work of the team.\n\n## 1.1 — The item\n\nChange src/lib.rs.\n\n## Reviews\n\n## Tests changed after RED\n- abc1234\n";

    assert_eq!(
        authored(description, harness),
        "\n## Tests changed after RED\n- abc1234"
    );
}

#[test]
fn a_description_that_is_the_harnesss_own_has_nothing_the_team_wrote() {
    let harness = "Work of the team.\n\nChange src/lib.rs.\n";

    assert_eq!(authored(harness, harness).trim(), "");
    assert_eq!(authored("", harness), "");
}

#[test]
fn lines_are_compared_without_their_indentation_and_a_changed_line_is_the_teams() {
    let harness = "Change src/lib.rs.\nExpected result\n";
    let description = "  Change src/lib.rs.  \nChange src/lib.rs and src/other.rs.\n";

    assert_eq!(authored(description, harness), "Change src/lib.rs and src/other.rs.");
}

#[test]
fn a_description_without_the_harnesss_text_is_all_the_teams() {
    assert_eq!(authored("Only mine.\nTwo lines.", ""), "Only mine.\nTwo lines.");
}

/// Generated file links do not turn the harness's item text into a human disclosure.
#[test]
fn file_links_at_any_publication_commit_do_not_count_as_authored_text() {
    let harness = "Change src/lib.rs:7 and `README.md`.\n";
    let description = "Change [src/lib.rs:7](https://github.com/octo/example/blob/0123456789012345678901234567890123456789/src/lib.rs#L7) and [`README.md`](https://github.com/octo/example/blob/abcdef0123456789012345678901234567890123/README.md).\n\n## Suppressions\n- `src/lib.rs`: required for compatibility.";
    assert_eq!(
        authored(description, harness),
        "\n## Suppressions\n- `src/lib.rs`: required for compatibility."
    );
    assert_eq!(
        authored("[src/lib.rs](https://example.com/custom)", "src/lib.rs"),
        "[src/lib.rs](https://example.com/custom)"
    );
}

/// Link normalization recognizes only the exact generated blob URL and label spelling.
#[test]
fn unrelated_blob_links_remain_authored() {
    for description in [
        "[src/lib.rs](https://github.com/octo/example/blob/short/src/lib.rs)",
        "[src/lib.rs](https://github.com/octo/example/blob/zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz/src/lib.rs)",
        "[src/lib.rs](https://example.com/blob/0123456789012345678901234567890123456789/src/lib.rs)",
        "[src/lib.rs](https://github.com/octo/example/blob/0123456789012345678901234567890123456789/src/other.rs)",
        "[src/lib.rs](https://github.com/octo/example/blob/0123456789012345678901234567890123456789)",
        "[src/lib.rs](https://github.com/octo/example/blob/0123456789012345678901234567890123456789/src/lib.rs",
    ] {
        assert_eq!(authored(description, "src/lib.rs"), description);
    }
}

#[test]
fn bracketed_file_links_keep_harness_lines_out_of_authored_text() {
    let harness = "Check `src/[x].rs`: the case is covered.";
    let description = "Check [`src/[x].rs`](https://github.com/octo/example/blob/0123456789012345678901234567890123456789/src/%5Bx%5D.rs): the case is covered.";
    assert_eq!(authored(description, harness), "");
    let custom = "Check [`src/[x].rs`](https://example.com/custom): the case is covered.";
    assert_eq!(authored(custom, harness), custom);
}

#[test]
fn generated_link_labels_use_balanced_brackets_and_ignore_code_punctuation() {
    for (label, path) in [
        ("src/[x].rs", "src/%5Bx%5D.rs"),
        ("`src/[x](y).rs`", "src/%5Bx%5D%28y%29.rs"),
    ] {
        let description = format!(
            "First [{label}](https://github.com/octo/example/blob/0123456789012345678901234567890123456789/{path}), then [{label}](https://github.com/octo/example/blob/0123456789012345678901234567890123456789/{path})."
        );
        assert_eq!(authored(&description, &format!("First {label}, then {label}.")), "");
    }
}

#[test]
fn description_refresh_unlinks_only_generated_harness_lines() {
    let linked = "See [`src/[x].rs:7`](https://github.com/octo/example/blob/0123456789012345678901234567890123456789/src/%5Bx%5D.rs#L7).\nAn existing [guide](https://example.com/guide).\nCustom [src/a.rs](https://github.com/octo/example/blob/0123456789012345678901234567890123456789/src/a.rs).\n";
    let harness = "See `src/[x].rs:7`.\nAn existing [guide](https://example.com/guide).\n";
    assert_eq!(
        unlinked_harness_files(linked, harness),
        "See `src/[x].rs:7`.\nAn existing [guide](https://example.com/guide).\nCustom [src/a.rs](https://github.com/octo/example/blob/0123456789012345678901234567890123456789/src/a.rs).\n"
    );
}

#[test]
fn description_refresh_matches_harness_lines_containing_commit_links() {
    let harness = "Compare abcdef0 in src/lib.rs:7.\nCompare `abcdef0` in `src/lib.rs:8`.\n";
    let commit = "abcdef0123456789abcdef0123456789abcdef01";
    let linked = format!(
        "Compare [`abcdef0`](https://github.com/octo/example/commit/{commit}) in [src/lib.rs:7](https://github.com/octo/example/blob/{commit}/src/lib.rs#L7).\nCompare [`abcdef0`](https://github.com/octo/example/commit/{commit}) in [`src/lib.rs:8`](https://github.com/octo/example/blob/{commit}/src/lib.rs#L8).\n"
    );
    let expected = format!(
        "Compare [`abcdef0`](https://github.com/octo/example/commit/{commit}) in src/lib.rs:7.\nCompare [`abcdef0`](https://github.com/octo/example/commit/{commit}) in `src/lib.rs:8`.\n"
    );

    assert_eq!(unlinked_harness_files(&linked, harness), expected);
}

#[test]
fn description_refresh_preserves_another_repository_on_a_harness_line() {
    let harness = "See `src/lib.rs:7`.\n";
    let external = "See [`src/lib.rs:7`](https://github.com/acme/docs/blob/0123456789012345678901234567890123456789/src/lib.rs#L7).\n";
    assert_eq!(
        unlinked_harness_files_in_repository(external, harness, "https://github.com/octo/example"),
        external
    );
    let local = "See [`src/lib.rs:7`](https://github.com/octo/example/blob/0123456789012345678901234567890123456789/src/lib.rs#L7).\n";
    assert_eq!(
        unlinked_harness_files_in_repository(local, harness, "https://github.com/octo/example"),
        harness
    );
}

/// Keeps the existing publication fixtures scoped to their original repository.
fn unlinked_harness_files(description: &str, harness: &str) -> String {
    unlinked_harness_files_in_repository(description, harness, "https://github.com/octo/example")
}

#[test]
fn description_refresh_matches_uppercase_commit_labels() {
    let harness = "Compare ABCDEF0 in src/lib.rs:7.\n";
    let commit = "abcdef0123456789abcdef0123456789abcdef01";
    let linked = format!(
        "Compare [`ABCDEF0`](https://github.com/octo/example/commit/{commit}) in [src/lib.rs:7](https://github.com/octo/example/blob/{commit}/src/lib.rs#L7).\n"
    );
    let expected = format!("Compare [`ABCDEF0`](https://github.com/octo/example/commit/{commit}) in src/lib.rs:7.\n");
    assert_eq!(unlinked_harness_files(&linked, harness), expected);
}

#[test]
fn description_refresh_restores_escaped_bare_file_labels() {
    for (label, encoded, original) in [
        (r"src/a\]b.rs", "src/a%5Db.rs", "src/a]b.rs"),
        (r"src/a\[b.rs", "src/a%5Bb.rs", "src/a[b.rs"),
        (r"src/a\\b.rs", "src/a%5Cb.rs", r"src/a\b.rs"),
    ] {
        let harness = format!("See {original}.\n");
        let description = format!(
            "See [{label}](https://github.com/octo/example/blob/0123456789012345678901234567890123456789/{encoded}).\n"
        );
        assert_eq!(unlinked_harness_files(&description, &harness), harness);
    }
}

#[test]
fn authored_recognizes_file_links_with_blob_directories() {
    for repository in ["octo/example", "blob/example", "octo/blob"] {
        for path in ["src/blob/lib.rs", "blob/src/blob/lib.rs"] {
            let harness = format!("See `{path}:7`.\n");
            let description = format!(
                "See [`{path}:7`](https://github.com/{repository}/blob/0123456789012345678901234567890123456789/{path}#L7).\nAuthor details."
            );
            assert_eq!(authored(&description, &harness), "Author details.");
        }
    }
}

#[test]
fn description_refresh_restores_file_links_with_blob_directories() {
    for repository in ["octo/example", "blob/example", "octo/blob"] {
        for path in ["src/blob/lib.rs", "blob/src/blob/lib.rs"] {
            let repository = format!("https://github.com/{repository}");
            let harness = format!("See `{path}:7`.\n");
            let description =
                format!("See [`{path}:7`]({repository}/blob/0123456789012345678901234567890123456789/{path}#L7).\n");
            assert_eq!(
                unlinked_harness_files_in_repository(&description, &harness, &repository),
                harness
            );
        }
    }
}

#[tokio::test]
async fn twenty_edited_tests_are_one_group_with_every_reason_and_two_kinds_are_two_groups() {
    let texts = texts().await;
    let mut issues: Vec<Issue> = (1..=20).map(|n| edited(&format!("tests/{n}.rs"), n)).collect();
    let asked = questions(&texts, &team(), &task(), &issues, AskReason::OnlyTheHumanMayAllow, 0).unwrap();
    assert_eq!(asked.file.entries().len(), 1);
    assert_eq!(asked.subjects.len(), 20);
    for issue in &issues {
        assert!(asked.file.entries()[0].body().contains(&reason(&texts, issue).unwrap()));
    }
    issues.push(Issue::TestChanged {
        path: path("tests/deleted.rs"),
        how: TestChange::Deleted,
    });
    let asked = questions(&texts, &team(), &task(), &issues, AskReason::OnlyTheHumanMayAllow, 0).unwrap();
    assert_eq!(asked.file.entries().len(), 2);
    assert!(!asked.file.instructions().contains("`ok`"));
    assert!(asked.file.instructions().contains("allow except"));
}

#[tokio::test]
async fn grouped_answers_record_per_path_and_a_refusal_wins_for_a_path_in_two_groups() {
    let texts = texts().await;
    let issues = [
        edited("tests/a.rs", 1),
        edited("tests/b.rs", 2),
        marker("tests/a.rs", Marker::SkipsTest),
    ];
    for (first, second, allowed, refused) in [
        ("allow", "allow", vec![file("tests/a.rs"), file("tests/b.rs")], vec![]),
        ("refuse", "refuse", vec![], vec![file("tests/a.rs"), file("tests/b.rs")]),
        (
            "allow except tests/b.rs",
            "allow",
            vec![file("tests/a.rs")],
            vec![file("tests/b.rs")],
        ),
        ("allow", "refuse", vec![file("tests/b.rs")], vec![file("tests/a.rs")]),
    ] {
        let mut asked = questions(&texts, &team(), &task(), &issues, AskReason::PassesUsed, 2).unwrap();
        asked
            .file
            .set_verdict(number(1), Verdict::from_text(first).unwrap())
            .unwrap();
        asked
            .file
            .set_verdict(number(2), Verdict::from_text(second).unwrap())
            .unwrap();
        assert_eq!(
            grouped_decisions(&asked.subjects, &asked.file).unwrap(),
            Decisions { allowed, refused }
        );
    }
}

#[tokio::test]
async fn grouped_decisions_reject_invalid_verdicts_and_legacy_decisions_stay_compatible() {
    let texts = texts().await;
    for verdict in ["ok", "", "yes", "allow except tests/unknown.rs"] {
        let mut asked = questions(
            &texts,
            &team(),
            &task(),
            &[edited("tests/a.rs", 1)],
            AskReason::OnlyTheHumanMayAllow,
            0,
        )
        .unwrap();
        asked
            .file
            .set_verdict(number(1), Verdict::from_text(verdict).unwrap())
            .unwrap();
        assert!(
            matches!(
                grouped_decisions(&asked.subjects, &asked.file),
                Err(ChecksTextError::Answers(_))
            ),
            "{verdict}"
        );
    }
    let subjects = [file("tests/a.rs"), file("tests/b.rs")];
    let legacy = file_answered(&subjects, &[Some("ok"), Some("ALLOW it")]);
    assert_eq!(
        grouped_decisions(&subjects, &legacy).unwrap(),
        Decisions {
            allowed: vec![file("tests/b.rs")],
            refused: vec![file("tests/a.rs")]
        }
    );
}

// ---- findings about commits ---------------------------------------------------------------------------------------

fn note(digit: char, path_text: &str, lines: agent_core::decide::checks::Lines) -> CommitNote {
    CommitNote {
        finding: agent_core::decide::checks::commits::CommitFinding {
            commit: id(digit),
            path: path(path_text),
            red: id('1'),
        },
        subject: format!("Tidy the case {digit}"),
        author: "Ada Author".to_owned(),
        lines,
    }
}

fn commit_subject(digit: char, path_text: &str) -> Subject {
    Subject::Commit {
        commit: id(digit),
        path: path(path_text),
    }
}

fn text_lines(added: u32, removed: u32) -> agent_core::decide::checks::Lines {
    agent_core::decide::checks::Lines::Text { added, removed }
}

// Rule: all the commits of a round are one question, which shows each commit by its subject, its author and the lines it
// added to and took out of the test, and offers only the two words that apply to a commit.
#[tokio::test]
async fn the_commits_a_team_cannot_repair_are_one_question_that_shows_each() {
    let texts = texts().await;
    let commits = CommitQuestion {
        notes: vec![
            note('a', "tests/a.rs", text_lines(2, 5)),
            note('b', "tests/b.rs", agent_core::decide::checks::Lines::Binary),
        ],
        before: Vec::new(),
    };

    let asked = questions_with_commits(
        &texts,
        &team(),
        &task(),
        &[],
        &commits,
        AskReason::OnlyTheHumanMayAllow,
        0,
    )
    .unwrap();

    assert_eq!(
        asked.subjects,
        [commit_subject('a', "tests/a.rs"), commit_subject('b', "tests/b.rs")]
    );
    assert_eq!(asked.file.entries().len(), 1);
    let entry = &asked.file.entries()[0];
    assert_eq!(entry.title(), "Commits that changed frozen tests: 2");
    assert_eq!(
        entry.body(),
        "Only you may allow what the checks found here; the team cannot, whatever it tries.\n\n\
         These commits are in the branch for good and the team cannot undo them: only a rewrite of the published history could, and that is never done. A test is frozen from its `RED:` commit on; it changes later only in a `TEST-FIX:` commit of its own that touches test files only.\n\n\
         - commit aaaaaaa \"Tidy the case a\" by Ada Author changed `tests/a.rs`, a test frozen by the `RED:` commit 1111111: 2 lines added, 5 lines taken out\n\
         - commit bbbbbbb \"Tidy the case b\" by Ada Author replaced `tests/b.rs`, a binary test frozen by the `RED:` commit 1111111\n\n\
         Write `allow` to let the round go to its review with these commits as they are: the harness records each commit and path for the item and does not ask about them again, through fix passes, merges of the base, a split into parts and restarts of the daemon. A new commit that changes a frozen test is a new question. Write `refuse` to record that you refused them: nothing is sent back to the team, which cannot undo a commit that is in the branch; the refusal is kept as well and is not asked again. Use an explicit verdict."
    );
    assert!(entry.recommendation().is_some());
}

// Rule: what the human said about the item before is told in the question about a new commit.
#[tokio::test]
async fn a_question_about_a_new_commit_says_what_was_allowed_before() {
    let texts = texts().await;
    let commits = CommitQuestion {
        notes: vec![note('c', "tests/a.rs", text_lines(0, 1))],
        before: vec![commit_subject('a', "tests/a.rs"), file("tests/old.rs")],
    };

    let asked = questions_with_commits(
        &texts,
        &team(),
        &task(),
        &[],
        &commits,
        AskReason::OnlyTheHumanMayAllow,
        0,
    )
    .unwrap();

    let body = asked.file.entries()[0].body().to_owned();
    assert!(
        body.contains(
            "Already settled for this item and not asked again:\n- commit aaaaaaa in `tests/a.rs`\n- `tests/old.rs`\n"
        ),
        "{body}"
    );
    assert_eq!(asked.subjects, [commit_subject('c', "tests/a.rs")]);
}

// Rule: the question about commits follows those of the other issues, and each subject is in its own question.
#[tokio::test]
async fn the_question_about_commits_follows_the_questions_about_the_other_issues() {
    let texts = texts().await;
    let commits = CommitQuestion {
        notes: vec![note('a', "tests/a.rs", text_lines(1, 1))],
        before: Vec::new(),
    };

    let asked = questions_with_commits(
        &texts,
        &team(),
        &task(),
        &[Issue::NoTests, edited("tests/x.rs", 1)],
        &commits,
        AskReason::PassesUsed,
        2,
    )
    .unwrap();

    assert_eq!(asked.file.entries().len(), 3);
    assert_eq!(
        asked.subjects,
        [Subject::NoTests, file("tests/x.rs"), commit_subject('a', "tests/a.rs")]
    );
    assert_eq!(asked.file.entries()[2].number(), number(3));
    assert!(asked.file.entries()[2].body().contains("2 time(s)"));
    let rendered = asked.file.render();
    assert_eq!(
        agent_core::questions::QuestionsFile::parse(&rendered).unwrap(),
        asked.file
    );
}

// Rule: `allow` allows every commit of the question and `refuse` refuses every one; a commit is told from another by
// its commit and its path.
#[tokio::test]
async fn the_verdict_of_the_commit_question_reaches_each_commit_and_path() {
    let texts = texts().await;
    let commits = CommitQuestion {
        notes: vec![
            note('a', "tests/a.rs", text_lines(1, 1)),
            note('b', "tests/a.rs", text_lines(1, 1)),
        ],
        before: Vec::new(),
    };
    let asked = questions_with_commits(
        &texts,
        &team(),
        &task(),
        &[],
        &commits,
        AskReason::OnlyTheHumanMayAllow,
        0,
    )
    .unwrap();
    for (word, allowed, refused) in [
        ("allow", asked.subjects.clone(), Vec::new()),
        ("refuse", Vec::new(), asked.subjects.clone()),
    ] {
        let mut answered = asked.file.clone();
        answered
            .set_verdict(number(1), Verdict::from_text(word).unwrap())
            .unwrap();

        let decided = grouped_decisions(&asked.subjects, &answered).unwrap();

        assert_eq!(decided, Decisions { allowed, refused }, "{word}");
    }
}

// Rule: a subject that is a commit is named by its first digits and its path in a list.
#[tokio::test]
async fn a_commit_is_named_by_its_first_digits_and_its_path() {
    let texts = texts().await;

    assert_eq!(
        named(&texts, &commit_subject('a', "tests/a.rs")).unwrap(),
        "commit aaaaaaa in `tests/a.rs`"
    );
}

// Rule (review finding 5): what the human refused about a commit asks nothing of the lead, which cannot undo it.
#[tokio::test]
async fn the_lead_is_told_that_a_refusal_about_a_commit_asks_nothing_of_it() {
    let texts = texts().await;

    let text = answered(&texts).unwrap();

    assert!(
        text.contains("A commit that is already in the branch cannot be undone: where the human refused one, change nothing for it"),
        "{text}"
    );
}

// Rule: a test the base listed and the tip lost is told as such, naming it, and only the human may allow it.
#[tokio::test]
async fn the_reason_of_a_removed_test_names_it_and_says_only_the_human_may_allow_it() {
    let texts = texts().await;

    let text = reason(
        &texts,
        &Issue::RemovedTest {
            name: "census::tests::a_record_is_kept".to_owned(),
        },
    )
    .unwrap();

    for needle in ["census::tests::a_record_is_kept", "only the human"] {
        assert!(text.contains(needle), "lacks {needle:?}: {text}");
    }
    assert!(!text.contains("{{"), "{text}");
}

// Rule: the question about a removed test is titled with its name.
#[tokio::test]
async fn a_question_about_a_removed_test_is_titled_with_its_name() {
    let texts = texts().await;
    let name = "census::tests::a_record_is_kept";
    let issues = [Issue::RemovedTest { name: name.to_owned() }];

    let asked = questions(&texts, &team(), &task(), &issues, AskReason::OnlyTheHumanMayAllow, 0).unwrap();

    assert_eq!(asked.subjects, [Subject::RemovedTest { name: name.to_owned() }]);
    let entry = &asked.file.entries()[0];
    assert!(entry.title().contains(name), "{}", entry.title());
}
