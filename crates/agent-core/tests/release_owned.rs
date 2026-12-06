//! Which files of a repository with a release table belong to the harness.

use agent_core::config::Release;
use agent_core::release_plan::is_owned_file;
use agent_core::repo_path::{PathPatterns, RepoPath};

/// A repository path.
#[expect(clippy::expect_used, reason = "a test helper: a panic is a failed test")]
fn path(text: &str) -> RepoPath {
    text.parse().expect("a repository path")
}

/// The release table of the tests.
fn release() -> Release {
    Release {
        whatsnew: path("WhatsNew.md"),
        fragment: path("changes/next.md"),
        tags: vec!["agent".to_owned()],
    }
}

#[test]
fn the_fragment_the_whatsnew_file_the_lock_and_the_versioned_manifests_are_owned() {
    let versioned: PathPatterns = serde_json::from_value(serde_json::json!(["crates/*"])).expect("patterns");

    for owned in [
        "changes/next.md",
        "WhatsNew.md",
        "Cargo.lock",
        "crates/agent/Cargo.toml",
        "crates/agent-core/Cargo.toml",
    ] {
        assert!(is_owned_file(&release(), &versioned, &path(owned)), "{owned}");
    }
}

#[test]
fn other_files_are_not_owned() {
    let versioned: PathPatterns = serde_json::from_value(serde_json::json!(["crates/*"])).expect("patterns");

    for other in [
        "Cargo.toml",
        "crates/agent/src/main.rs",
        "crates/agent/src/Cargo.toml",
        "tools/Cargo.toml",
        "docs/WhatsNew.md",
    ] {
        assert!(!is_owned_file(&release(), &versioned, &path(other)), "{other}");
    }
}
