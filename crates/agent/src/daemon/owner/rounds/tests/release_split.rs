//! The release checks of a round with a release commit in force judge the commits before it in full, and only the
//! reserved release files after it.

use std::path::Path;
use std::str::FromStr;

use agent_core::config::{AbsolutePath, Release};
use agent_core::decide::checks::Issue;
use agent_core::decide::checks::release::reserved_release_issues;
use agent_core::decide::release_commits::{ReleaseCommit, release_commit_kind};
use agent_core::repo_path::{PathPattern, PathPatterns, RepoPath};
use agent_core::state::CommitId;
use agent_runtime::git::{CommitIdentity, Git};

use super::checks::{PendingRelease, release_inputs};
use super::rig::git;

/// The release settings of the fixture repository.
fn settings() -> Release {
    Release {
        whatsnew: RepoPath::try_from("WhatsNew.md".to_owned()).unwrap(),
        fragment: RepoPath::try_from("changes/next.md".to_owned()).unwrap(),
        tags: vec!["agent".into()],
    }
}

/// The crate directories that carry a version.
fn versioned() -> PathPatterns {
    vec!["crates/*".parse::<PathPattern>().unwrap()].try_into().unwrap()
}

/// Makes a commit of `files` written and `removed` deleted, with `subject`, and returns its id.
fn commit(dir: &Path, subject: &str, files: &[(&str, &str)], removed: &[&str]) -> CommitId {
    for (path, text) in files {
        let full = dir.join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, text).unwrap();
    }
    for path in removed {
        std::fs::remove_file(dir.join(path)).unwrap();
    }
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "--no-verify", "-m", subject]);
    CommitId::try_from(git(dir, &["rev-parse", "HEAD"])).unwrap()
}

/// A repository with a base, one team commit that adds a fragment and code, and the release commit of the harness that
/// removes the fragment and raises the crate's version. Returns the directory and the three commits.
fn release_branch() -> (tempfile::TempDir, CommitId, CommitId, CommitId) {
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "-q", "-b", "main"]);
    let base = commit(
        dir.path(),
        "Base",
        &[
            ("WhatsNew.md", "## agent 0.1.0\n"),
            (
                "crates/agent/Cargo.toml",
                "[package]\nname = \"agent\"\nversion = \"0.1.0\"\n",
            ),
            ("crates/agent/src/lib.rs", "pub const VALUE: u8 = 1;\n"),
        ],
        &[],
    );
    let team = commit(
        dir.path(),
        "Change the code",
        &[
            ("changes/next.md", "### Bug fixes\n- [agent] A fix.\n"),
            ("crates/agent/src/lib.rs", "pub const VALUE: u8 = 2;\n"),
        ],
        &[],
    );
    let release = commit(
        dir.path(),
        "Release agent 0.2.0 for #1",
        &[
            ("WhatsNew.md", "## agent 0.2.0\n"),
            (
                "crates/agent/Cargo.toml",
                "[package]\nname = \"agent\"\nversion = \"0.2.0\"\n",
            ),
        ],
        &["changes/next.md"],
    );
    (dir, base, team, release)
}

/// Opens the repository of `dir` as the git of a round.
fn open(dir: &Path) -> Git {
    let identity = CommitIdentity::new("Fixture Author".to_owned(), "fixture@example.com".to_owned(), None);
    Git::new(AbsolutePath::from_str(dir.to_str().unwrap()).unwrap(), identity)
}

#[tokio::test]
async fn the_commits_before_a_release_in_force_are_judged_in_full_and_the_release_is_not() {
    let (dir, base, team, release) = release_branch();
    let git = open(dir.path());
    let files = git.range_changes(&base, &release).await.unwrap();
    let pending = PendingRelease {
        release: release.clone(),
        before: team.clone(),
    };
    let (dirs, inputs) = release_inputs(&git, &base, &release, &settings(), &files, &versioned(), Some(&pending))
        .await
        .unwrap();

    assert!(inputs.files.iter().any(|file| file.path.as_str() == "changes/next.md"));
    assert!(inputs.texts.iter().any(|text| text.path.as_str() == "changes/next.md"));
    assert_eq!(reserved_release_issues(&settings(), &dirs, &inputs.after), Vec::new());
}

#[tokio::test]
async fn a_whatsnew_edit_after_a_release_in_force_is_flagged() {
    let (dir, base, team, release) = release_branch();
    let tip = commit(
        dir.path(),
        "Edit the notes",
        &[("WhatsNew.md", "## agent 0.2.1\n")],
        &[],
    );
    let git = open(dir.path());
    let files = git.range_changes(&base, &tip).await.unwrap();
    let pending = PendingRelease {
        release: release.clone(),
        before: team.clone(),
    };
    let (dirs, inputs) = release_inputs(&git, &base, &tip, &settings(), &files, &versioned(), Some(&pending))
        .await
        .unwrap();

    assert_eq!(
        reserved_release_issues(&settings(), &dirs, &inputs.after),
        vec![Issue::ReleaseFileTouched {
            path: RepoPath::try_from("WhatsNew.md".to_owned()).unwrap(),
        }]
    );
}

#[tokio::test]
async fn without_a_release_in_force_the_whole_round_is_checked_as_before() {
    let (dir, base, _team, release) = release_branch();
    let git = open(dir.path());
    let files = git.range_changes(&base, &release).await.unwrap();
    let (dirs, inputs) = release_inputs(&git, &base, &release, &settings(), &files, &versioned(), None)
        .await
        .unwrap();

    assert_eq!(inputs.after.len(), 0);
    assert_eq!(
        reserved_release_issues(&settings(), &dirs, &inputs.texts),
        vec![
            Issue::ReleaseFileTouched {
                path: RepoPath::try_from("WhatsNew.md".to_owned()).unwrap(),
            },
            Issue::ReleaseFileTouched {
                path: RepoPath::try_from("crates/agent/Cargo.toml".to_owned()).unwrap(),
            },
        ]
    );
}

#[tokio::test]
async fn a_reverted_release_is_checked_over_the_whole_round_as_before() {
    let (dir, base, _team, _release) = release_branch();
    let revert = commit(
        dir.path(),
        "Revert the release for #1",
        &[
            ("WhatsNew.md", "## agent 0.1.0\n"),
            (
                "crates/agent/Cargo.toml",
                "[package]\nname = \"agent\"\nversion = \"0.1.0\"\n",
            ),
            ("changes/next.md", "### Bug fixes\n- [agent] A fix.\n"),
        ],
        &[],
    );
    assert!(matches!(
        release_commit_kind("Revert the release for #1"),
        Some(ReleaseCommit::Revert { .. })
    ));
    let git = open(dir.path());
    let files = git.range_changes(&base, &revert).await.unwrap();
    let (dirs, inputs) = release_inputs(&git, &base, &revert, &settings(), &files, &versioned(), None)
        .await
        .unwrap();

    assert!(inputs.files.iter().any(|file| file.path.as_str() == "changes/next.md"));
    assert_eq!(inputs.after.len(), 0);
    assert_eq!(reserved_release_issues(&settings(), &dirs, &inputs.texts), Vec::new());
}
