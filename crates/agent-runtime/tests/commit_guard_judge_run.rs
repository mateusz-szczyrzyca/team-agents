//! The second look at a run: every commit it made is judged again by the rule of the commit guard, whatever way it was
//! made, over real repositories in temporary directories.

#![cfg(test)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::str::FromStr;

use agent_core::config::{AbsolutePath, Checks};
use agent_core::ids::BranchName;
use agent_core::repo_path::{PathPattern, PathPatterns, RepoPath};
use agent_core::state::CommitId;
use agent_runtime::commit_guard::{Bypassed, GuardError, GuardStep, judge_run};
use agent_runtime::git::{CommitIdentity, Git};

/// Runs real git for the setup of a test and returns its output without the last line break.
fn raw(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "Fixture Author")
        .env("GIT_AUTHOR_EMAIL", "fixture@example.com")
        .env("GIT_COMMITTER_NAME", "Fixture Author")
        .env("GIT_COMMITTER_EMAIL", "fixture@example.com")
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8(output.stdout)
        .unwrap()
        .trim_end_matches('\n')
        .to_owned()
}

fn handle(dir: &Path) -> Git {
    Git::new(
        AbsolutePath::from_str(dir.to_str().unwrap()).unwrap(),
        CommitIdentity::new("t".to_owned(), "t@example.com".to_owned(), None),
    )
}

fn write(repo: &Path, name: &str, text: &str) {
    let path = repo.join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn commit(repo: &Path, subject: &str) -> CommitId {
    raw(repo, &["add", "-A"]);
    raw(repo, &["commit", "-q", "-m", subject]);
    raw(repo, &["rev-parse", "HEAD"]).parse().unwrap()
}

fn rules() -> Checks {
    Checks {
        test_paths: PathPatterns::try_from(vec!["tests/".parse::<PathPattern>().unwrap()]).unwrap(),
        ..Checks::default()
    }
}

fn base() -> BranchName {
    "main".parse().unwrap()
}

fn path(text: &str) -> RepoPath {
    text.parse().unwrap()
}

/// A branch `feature` that left `main` (also the remote-tracking `origin/main`) with a `RED:` commit that added
/// `tests/a.rs`, and the commit the run starts from: the `RED:` commit itself.
struct Round {
    /// Keeps the directory.
    _tmp: tempfile::TempDir,
    repo: PathBuf,
    red: CommitId,
}

fn round() -> Round {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().canonicalize().unwrap().join("repo");
    std::fs::create_dir(&repo).unwrap();
    raw(&repo, &["init", "-q", "-b", "main"]);
    write(&repo, "README.md", "readme\n");
    commit(&repo, "Start");
    raw(&repo, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
    raw(&repo, &["switch", "-q", "-c", "feature"]);
    write(&repo, "tests/a.rs", "one\ntwo\nthree\n");
    write(&repo, "src/a.rs", "stub\n");
    let red = commit(&repo, "RED: parse a line");
    Round { _tmp: tmp, repo, red }
}

fn head(round: &Round) -> CommitId {
    raw(&round.repo, &["rev-parse", "HEAD"]).parse().unwrap()
}

async fn judged(round: &Round, from: &CommitId) -> Result<Vec<Bypassed>, GuardError> {
    judge_run(&handle(&round.repo), &rules(), &base(), from, &head(round)).await
}

#[tokio::test]
async fn a_green_commit_that_edits_a_frozen_test_is_named_with_its_path() {
    let round = round();
    write(&round.repo, "tests/a.rs", "one\ntwo\n");
    write(&round.repo, "src/a.rs", "code\n");
    let green = commit(&round.repo, "GREEN: parse a line");

    let found = judged(&round, &round.red).await.unwrap();

    assert_eq!(
        found,
        vec![Bypassed {
            commit: green,
            paths: vec![path("tests/a.rs")]
        }]
    );
}

#[tokio::test]
async fn a_commit_before_the_start_of_the_run_is_not_named() {
    let round = round();
    write(&round.repo, "tests/a.rs", "one\n");
    commit(&round.repo, "GREEN: an edit of an earlier run");
    let from = head(&round);
    write(&round.repo, "src/a.rs", "code\n");
    commit(&round.repo, "GREEN: parse a line");

    assert_eq!(judged(&round, &from).await.unwrap(), Vec::new());
}

#[tokio::test]
async fn a_test_fix_commit_of_test_files_alone_is_not_named() {
    let round = round();
    write(&round.repo, "tests/a.rs", "one\ntwo\n");
    commit(&round.repo, "TEST-FIX: drop a wrong line");

    assert_eq!(judged(&round, &round.red).await.unwrap(), Vec::new());
}

#[tokio::test]
async fn a_test_fix_commit_that_also_changes_code_is_named_with_the_other_files() {
    let round = round();
    write(&round.repo, "tests/a.rs", "one\ntwo\n");
    write(&round.repo, "src/a.rs", "code\n");
    let mixed = commit(&round.repo, "TEST-FIX: drop a wrong line");

    let found = judged(&round, &round.red).await.unwrap();

    assert_eq!(
        found,
        vec![Bypassed {
            commit: mixed,
            paths: vec![path("src/a.rs")]
        }]
    );
}

#[tokio::test]
async fn a_merge_of_the_base_is_not_judged() {
    let round = round();
    raw(&round.repo, &["switch", "-q", "main"]);
    write(&round.repo, "tests/a.rs", "base\n");
    commit(&round.repo, "Base moves on");
    raw(&round.repo, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
    raw(&round.repo, &["switch", "-q", "feature"]);
    raw(
        &round.repo,
        &["merge", "-q", "-X", "theirs", "-m", "Merge main", "main"],
    );

    assert_eq!(judged(&round, &round.red).await.unwrap(), Vec::new());
}

#[tokio::test]
async fn an_unchanged_head_needs_no_git_and_names_nothing() {
    let round = round();
    let from = head(&round);

    let found = judge_run(&handle(&round.repo.join("missing")), &rules(), &base(), &from, &from)
        .await
        .unwrap();

    assert_eq!(found, Vec::new());
}

#[tokio::test]
async fn a_base_that_git_does_not_know_is_a_git_error_of_the_merge_base_step() {
    let round = round();
    write(&round.repo, "src/a.rs", "code\n");
    commit(&round.repo, "GREEN: parse a line");
    let other: BranchName = "nowhere".parse().unwrap();

    let error = judge_run(&handle(&round.repo), &rules(), &other, &round.red, &head(&round))
        .await
        .unwrap_err();

    assert!(
        matches!(
            error,
            GuardError::Git {
                step: GuardStep::MergeBase,
                ..
            }
        ),
        "{error:?}"
    );
}
