//! The hook deadline is fail-open, including a guard that never produces an answer.

use super::*;
use std::process::{Command, Output};

#[test]
fn every_guard_status_has_an_explicit_fail_open_disposition() {
    for status in 0..=u8::MAX {
        let expected = match status {
            REFUSED => Disposition::Refuse,
            124 | 137 => Disposition::Late,
            _ => Disposition::Allow,
        };
        assert_eq!(disposition(status), expected, "status {status}");
    }
}

fn git(repo: &Path, args: &[&str]) -> Output {
    Command::new("git")
        .args(args)
        .current_dir(repo)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "Fixture Author")
        .env("GIT_AUTHOR_EMAIL", "fixture@example.com")
        .env("GIT_COMMITTER_NAME", "Fixture Author")
        .env("GIT_COMMITTER_EMAIL", "fixture@example.com")
        .output()
        .unwrap()
}

#[test]
fn a_guard_that_never_answers_allows_the_commit_and_warns_once() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let repo = root.join("repo");
    let home = root.join("home");
    let hooks = home.join("tasks/run/hooks");
    std::fs::create_dir(&repo).unwrap();
    std::fs::create_dir_all(&hooks).unwrap();
    assert_eq!(git(&repo, &["init", "-q", "-b", "main"]).status.code(), Some(0));
    let fifo = root.join("never-answers");
    assert_eq!(Command::new("mkfifo").arg(&fifo).status().unwrap().code(), Some(0));
    let agent = root.join("agent");
    std::fs::write(&agent, format!("#!/bin/sh\nexec cat {}\n", quoted(&fifo).unwrap())).unwrap();
    std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(HOOK_MODE)).unwrap();
    let hook = hooks.join(COMMIT_MSG);
    std::fs::write(
        &hook,
        hook_text(
            COMMIT_MSG,
            &agent,
            &repo.join(".git"),
            &repo.join(".git/hooks/commit-msg"),
            Duration::from_millis(50),
        )
        .unwrap(),
    )
    .unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(HOOK_MODE)).unwrap();

    let output = Command::new("timeout")
        .args(["--kill-after=1s", "2s", "git", "-c", "commit.gpgsign=false", "-c"])
        .arg(format!("core.hooksPath={}", hooks.display()))
        .args([
            "-c",
            "user.name=Fixture Author",
            "-c",
            "user.email=fixture@example.com",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "Commit despite an unavailable guard",
        ])
        .current_dir(&repo)
        .env("AGENTS_HOME", &home)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(0));
    assert_eq!(
        String::from_utf8(output.stderr).unwrap(),
        "team-agents: commit guard timed out; allowing commit\n"
    );
    assert_eq!(
        std::fs::read_to_string(home.join("tasks/run/commit-guard-calls")).unwrap(),
        "guard 124\n"
    );
    assert_eq!(
        String::from_utf8(git(&repo, &["rev-list", "--count", "HEAD"]).stdout).unwrap(),
        "1\n"
    );
}

#[test]
fn a_guard_returning_forced_termination_status_allows_the_commit_and_warns() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let repo = root.join("repo");
    let home = root.join("home");
    let hooks = home.join("tasks/run/hooks");
    std::fs::create_dir(&repo).unwrap();
    std::fs::create_dir_all(&hooks).unwrap();
    assert_eq!(git(&repo, &["init", "-q", "-b", "main"]).status.code(), Some(0));
    let agent = root.join("agent");
    std::fs::write(&agent, "#!/bin/sh\nexit 137\n").unwrap();
    std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(HOOK_MODE)).unwrap();
    let hook = hooks.join(COMMIT_MSG);
    std::fs::write(
        &hook,
        hook_text(
            COMMIT_MSG,
            &agent,
            &repo.join(".git"),
            &repo.join(".git/hooks/commit-msg"),
            Duration::from_millis(50),
        )
        .unwrap(),
    )
    .unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(HOOK_MODE)).unwrap();

    let output = Command::new("timeout")
        .args(["--kill-after=1s", "2s", "git", "-c", "commit.gpgsign=false", "-c"])
        .arg(format!("core.hooksPath={}", hooks.display()))
        .args([
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "Commit despite a forcibly terminated guard",
        ])
        .current_dir(&repo)
        .env("AGENTS_HOME", &home)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "Fixture Author")
        .env("GIT_AUTHOR_EMAIL", "fixture@example.com")
        .env("GIT_COMMITTER_NAME", "Fixture Author")
        .env("GIT_COMMITTER_EMAIL", "fixture@example.com")
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(0));
    assert_eq!(
        String::from_utf8(output.stderr).unwrap(),
        "team-agents: commit guard timed out; allowing commit\n"
    );
    assert_eq!(
        std::fs::read_to_string(home.join("tasks/run/commit-guard-calls")).unwrap(),
        "guard 137\n"
    );
    assert_eq!(
        String::from_utf8(git(&repo, &["rev-list", "--count", "HEAD"]).stdout).unwrap(),
        "1\n"
    );
}
