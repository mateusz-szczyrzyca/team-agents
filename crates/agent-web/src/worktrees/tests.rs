//! Unit tests of the worktrees page: the orphan mark, the order, the measurement and the cache.

use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::{Duration, Instant};

use agent_core::config::RepoName;
use agent_core::ids::{AgentName, TaskId, TeamId};
use agent_core::state::Timestamp;
use agent_core::status::TaskStatus;
use time::UtcDateTime;

use super::{MeasureError, Measured, Named, REFRESH_EVERY, Row, SizeCache, measure, order, rows};

/// The moment `secs` seconds after the Unix epoch.
fn at(secs: i64) -> Timestamp {
    let value = UtcDateTime::from_unix_timestamp(secs).expect("a valid Unix time");
    Timestamp::from_utc(value).expect("a valid timestamp")
}

/// A named worktree of the repository `example` for `task`, run by `agent` with `status`.
fn named(task: &str, agent: &str, status: TaskStatus) -> Named {
    Named {
        team: TeamId::from_str("team-20261111-193000-a1b2").expect("a team id"),
        repo: RepoName::from_str("example").expect("a repository name"),
        task: TaskId::from_str(task).expect("a task id"),
        agent: AgentName::from_str(agent).expect("an agent name"),
        status,
        closed: false,
    }
}

/// The directory of `task` in the repository `example` under `root`.
fn worktree(root: &Path, task: &str) -> PathBuf {
    root.join("worktrees").join("example").join(task)
}

#[test]
fn an_unnamed_directory_on_disk_is_an_orphan() {
    let root = PathBuf::from("/home/example");
    let known = worktree(&root, "task-20261111-193000-aaaa");
    let stray = worktree(&root, "task-20261111-000000-zzzz");

    let rows = rows(
        vec![named("task-20261111-193000-aaaa", "example-1", TaskStatus::Running)],
        vec![known.clone(), stray.clone()],
    );

    let orphan_of = |path: &Path| rows.iter().find(|row| row.path == path).map(|row| row.orphan);
    assert_eq!(orphan_of(&known), Some(false));
    assert_eq!(orphan_of(&stray), Some(true));
}

#[test]
fn running_tasks_come_first_then_the_newest_activity() {
    let root = PathBuf::from("/home/example");
    let measured = |secs: i64| Measured {
        bytes: 0,
        last_change: Some(at(secs)),
        last_commit: None,
        at: Instant::now(),
    };
    let mut rows: Vec<Row> = vec![
        ("task-20261111-100001-io01", TaskStatus::Done, 100),
        ("task-20261111-100002-ro01", TaskStatus::Running, 200),
        ("task-20261111-100003-in01", TaskStatus::Done, 300),
        ("task-20261111-100004-rn01", TaskStatus::Running, 400),
    ]
    .into_iter()
    .map(|(task, status, secs)| Row {
        path: worktree(&root, task),
        named: Some(named(task, "example-1", status)),
        orphan: false,
        measured: Some(measured(secs)),
    })
    .collect();

    order(&mut rows);

    let tasks: Vec<&str> = rows
        .iter()
        .filter_map(|row| row.named.as_ref().map(|named| named.task.as_str()))
        .collect();
    assert_eq!(
        tasks,
        [
            "task-20261111-100004-rn01",
            "task-20261111-100002-ro01",
            "task-20261111-100003-in01",
            "task-20261111-100001-io01",
        ]
    );
}

#[test]
fn the_size_of_a_known_tree_counts_its_files() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    std::fs::create_dir_all(directory.path().join("src"))?;
    std::fs::write(directory.path().join("src").join("big.txt"), vec![b'x'; 10 * 1024])?;

    let measured = measure(directory.path())?;

    assert!(
        measured.bytes >= 10 * 1024,
        "the tree holds 10 KiB of files, got {} bytes",
        measured.bytes
    );
    assert!(measured.last_change.is_some());
    Ok(())
}

#[test]
fn the_last_commit_of_a_repository_is_read_from_git() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let init = std::process::Command::new("git")
        .current_dir(directory.path())
        .args(["init", "--quiet"])
        .status()?;
    assert!(init.success());
    std::fs::write(directory.path().join("file.txt"), "text")?;
    let add = std::process::Command::new("git")
        .current_dir(directory.path())
        .args(["add", "file.txt"])
        .status()?;
    assert!(add.success());
    let commit = std::process::Command::new("git")
        .current_dir(directory.path())
        .args([
            "-c",
            "user.name=example",
            "-c",
            "user.email=example@example.com",
            "commit",
            "--quiet",
            "-m",
            "Add a file",
        ])
        .status()?;
    assert!(commit.success());

    let measured = measure(directory.path())?;

    assert!(
        measured.last_commit.is_some(),
        "the commit at HEAD gives the last commit time"
    );
    Ok(())
}

#[test]
fn a_directory_that_does_not_exist_cannot_be_measured() {
    let missing = PathBuf::from("/nonexistent/agent-web/worktree");
    assert!(matches!(measure(&missing), Err(MeasureError::Read { .. })));
}

#[test]
fn the_cache_is_not_measured_again_within_five_minutes() {
    let cache = SizeCache::default();
    let path = PathBuf::from("/home/example/worktrees/example/task-20261111-193000-aaaa");
    let started = Instant::now();

    assert!(
        cache.needs_measure(&path, started),
        "a directory never measured is measured"
    );
    cache.begin(&path, started);

    assert!(!cache.needs_measure(&path, started + Duration::from_secs(299)));
    assert!(cache.needs_measure(&path, started + REFRESH_EVERY + Duration::from_secs(1)));
}
