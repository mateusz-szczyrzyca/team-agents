//! The crates a release raises are the versioned directories whose code the round changes.

use agent_core::config::Checks;
use agent_core::decide::checks::versions::code_changed_dirs;
use agent_core::decide::checks::{Change, FileChange, Lines};
use agent_core::repo_path::{PathPatterns, RepoPath};

/// A repository path.
#[expect(clippy::expect_used, reason = "a test helper: a panic is a failed test")]
fn path(text: &str) -> RepoPath {
    text.parse().expect("a repository path")
}

/// A change of `text` that adds one line.
fn modified(text: &str) -> FileChange {
    FileChange {
        path: path(text),
        change: Change::Modified,
        lines: Lines::Text { added: 1, removed: 0 },
    }
}

/// Patterns from their texts.
#[expect(clippy::expect_used, reason = "a test helper: a panic is a failed test")]
fn patterns(texts: &[&str]) -> PathPatterns {
    serde_json::from_value(serde_json::json!(texts)).expect("patterns")
}

#[test]
fn only_the_versioned_directories_with_changed_code_are_released() {
    let rules = Checks {
        test_paths: patterns(&["**/tests.rs", "crates/*/tests/**"]),
        ..Checks::default()
    };
    let versioned = patterns(&["crates/*"]);
    let files = [
        modified("crates/agent-core/src/lib.rs"),
        modified("crates/agent-runtime/src/tests.rs"),
        modified("crates/agent-web/Cargo.toml"),
        modified("crates/agent/src/main.rs"),
        modified("docs/architecture.md"),
    ];

    let found = code_changed_dirs(&rules, &versioned, &files);

    assert_eq!(found, [path("crates/agent-core"), path("crates/agent")]);
}

#[test]
fn a_moved_file_counts_for_the_directory_it_left() {
    let versioned = patterns(&["crates/*"]);
    let files = [FileChange {
        path: path("crates/agent-web/src/new.rs"),
        change: Change::Renamed {
            from: path("crates/agent-core/src/old.rs"),
        },
        lines: Lines::Text { added: 0, removed: 0 },
    }];

    let found = code_changed_dirs(&Checks::default(), &versioned, &files);

    assert_eq!(found, [path("crates/agent-web"), path("crates/agent-core")]);
}
