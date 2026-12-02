//! Unit tests of the worktrees page: the orphan mark, the order, the measurement and the cache.

use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::{Duration, Instant};

use agent_core::config::{AbsolutePath, RepoName};
use agent_core::ids::{AgentName, TaskId, TeamId};
use agent_core::local_time::Zone;
use agent_core::state::Timestamp;
use agent_core::status::TaskStatus;
use agent_runtime::store::Home;
use time::UtcDateTime;

use super::{
    Branch, Checkout, Failure, Listing, MeasureError, Measured, Named, Outcome, Owner, REFRESH_EVERY, Row, SizeCache,
    branch, git, listing, markup, measure, order, refresh, skip_vanished,
};
use super::{DiffError, GitCommand, diff_markup_with, read_capped};
use super::{Links, markup_linked};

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

    let home = Home::new(&AbsolutePath::from_str("/home/example").expect("an absolute path"));
    let checkout = |path: &PathBuf| Checkout {
        path: path.clone(),
        branch: Branch::NotACheckout,
    };

    let listing = listing(
        &home,
        vec![named("task-20261111-193000-aaaa", "example-1", TaskStatus::Running)],
        vec![checkout(&known), checkout(&stray)],
        &SizeCache::default(),
    );

    let orphan_of = |path: &Path| {
        listing
            .rows
            .iter()
            .find(|row| row.path == path)
            .map(|row| matches!(row.owner, Owner::Orphan))
    };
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
        owner: Owner::Task(named(task, "example-1", status)),
        branch: Branch::NotACheckout,
        outcome: Some(Outcome::Measured(measured(secs))),
    })
    .collect();

    order(&mut rows);

    let tasks: Vec<&str> = rows
        .iter()
        .filter_map(|row| match &row.owner {
            Owner::Task(named) => Some(named.task.as_str()),
            Owner::Orphan => None,
        })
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
        cache.try_begin(&path, started),
        "a directory never measured is measured"
    );

    assert!(!cache.try_begin(&path, started + Duration::from_secs(299)));
    cache.finish(&path, Outcome::Failed(Failure::Stopped));
    assert!(cache.try_begin(&path, started + REFRESH_EVERY + Duration::from_secs(1)));
}

/// A git repository in `directory` with one commit made at the Unix time `secs`.
fn commit_at(directory: &Path, secs: i64) -> Result<(), Box<dyn std::error::Error>> {
    let git = |arguments: &[&str]| -> Result<(), Box<dyn std::error::Error>> {
        let status = std::process::Command::new("git")
            .current_dir(directory)
            .env("GIT_AUTHOR_DATE", format!("@{secs} +0000"))
            .env("GIT_COMMITTER_DATE", format!("@{secs} +0000"))
            .args(["-c", "user.name=example", "-c", "user.email=example@example.com"])
            .args(arguments)
            .status()?;
        assert!(status.success(), "git {arguments:?} failed");
        Ok(())
    };
    git(&["init", "--quiet", "--initial-branch=main"])?;
    std::fs::write(directory.join("file.txt"), "text")?;
    git(&["add", "file.txt"])?;
    git(&["commit", "--quiet", "--no-verify", "-m", "Add a file"])
}

/// The bytes the disk gives `path` itself, not what is below it.
fn blocks_of(path: &Path) -> Result<u64, Box<dyn std::error::Error>> {
    use std::os::unix::fs::MetadataExt;
    Ok(std::fs::symlink_metadata(path)?.blocks() * 512)
}

#[test]
fn the_size_of_a_known_tree_is_the_blocks_of_its_entries() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let source = directory.path().join("src");
    std::fs::create_dir_all(&source)?;
    let big = source.join("big.txt");
    std::fs::write(&big, vec![b'x'; 10 * 1024])?;

    let measured = measure(directory.path())?;

    let expected = blocks_of(directory.path())? + blocks_of(&source)? + blocks_of(&big)?;
    assert_eq!(measured.bytes, expected);
    assert!(
        blocks_of(&big)? >= 10 * 1024,
        "the file takes whole blocks of its 10 KiB"
    );
    Ok(())
}

#[test]
fn a_symbolic_link_counts_as_itself_and_not_as_its_target() -> Result<(), Box<dyn std::error::Error>> {
    let outside = tempfile::tempdir()?;
    std::fs::write(outside.path().join("huge.bin"), vec![b'x'; 256 * 1024])?;
    let tree = tempfile::tempdir()?;
    let link = tree.path().join("link");
    std::os::unix::fs::symlink(outside.path(), &link)?;

    let measured = measure(tree.path())?;

    assert_eq!(measured.bytes, blocks_of(tree.path())? + blocks_of(&link)?);
    Ok(())
}

#[test]
fn an_entry_that_vanished_is_skipped_and_another_failure_is_kept() {
    let gone = || MeasureError::Read {
        path: PathBuf::from("/gone"),
        source: std::io::Error::from(std::io::ErrorKind::NotFound),
    };
    let denied = || MeasureError::Read {
        path: PathBuf::from("/denied"),
        source: std::io::Error::from(std::io::ErrorKind::PermissionDenied),
    };

    assert!(matches!(skip_vanished(Err(gone())), Ok(())));
    assert!(matches!(
        skip_vanished(Err(denied())),
        Err(MeasureError::Read { source, .. }) if source.kind() == std::io::ErrorKind::PermissionDenied
    ));
}

#[test]
fn the_branch_is_read_from_a_git_directory_a_gitdir_file_and_a_detached_head() -> Result<(), Box<dyn std::error::Error>>
{
    let directory = tempfile::tempdir()?;
    let checkout = directory.path().join("checkout");
    std::fs::create_dir_all(checkout.join(".git"))?;
    std::fs::write(checkout.join(".git").join("HEAD"), "ref: refs/heads/feature/x\n")?;
    let linked = directory.path().join("linked");
    std::fs::create_dir_all(&linked)?;
    std::fs::create_dir_all(directory.path().join("admin"))?;
    std::fs::write(directory.path().join("admin").join("HEAD"), "ref: refs/heads/main\n")?;
    std::fs::write(linked.join(".git"), "gitdir: ../admin\n")?;
    let detached = directory.path().join("detached");
    std::fs::create_dir_all(detached.join(".git"))?;
    std::fs::write(
        detached.join(".git").join("HEAD"),
        "0123456789abcdef0123456789abcdef01234567\n",
    )?;
    let broken = directory.path().join("broken");
    std::fs::create_dir_all(&broken)?;
    std::fs::write(broken.join(".git"), "not a gitdir line")?;
    let plain = directory.path().join("plain");
    std::fs::create_dir_all(&plain)?;

    assert_eq!(branch(&checkout), Branch::On("feature/x".to_owned()));
    assert_eq!(branch(&linked), Branch::On("main".to_owned()));
    assert_eq!(branch(&detached), Branch::Detached);
    assert_eq!(branch(&broken), Branch::Unreadable(std::io::ErrorKind::InvalidData));
    assert_eq!(branch(&plain), Branch::NotACheckout);
    Ok(())
}

#[test]
fn a_directory_inside_another_repository_has_no_commit_of_its_own() -> Result<(), Box<dyn std::error::Error>> {
    let repository = tempfile::tempdir()?;
    commit_at(repository.path(), 1_000_000)?;
    let orphan = repository
        .path()
        .join("worktrees")
        .join("example")
        .join("task-20261111-000000-zzzz");
    std::fs::create_dir_all(&orphan)?;

    let measured = measure(&orphan)?;

    assert_eq!(measured.last_commit, None);
    Ok(())
}

#[test]
fn the_last_commit_time_is_the_time_of_the_commit() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    commit_at(directory.path(), 1_000_000)?;

    let measured = measure(directory.path())?;

    assert_eq!(measured.last_commit, Some(at(1_000_000)));
    Ok(())
}

#[test]
fn a_git_command_that_runs_too_long_is_killed() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;

    let result = git(
        directory.path(),
        &["-c", "alias.slow=!sleep 2", "slow"],
        Duration::from_millis(100),
    );

    assert!(matches!(result, Err(MeasureError::GitTimeout { .. })));
    Ok(())
}

/// Waits until `cache` holds an outcome for every path of `paths`.
async fn wait_for_outcomes(cache: &SizeCache, paths: &[PathBuf]) {
    for _ in 0..1000 {
        if paths.iter().all(|path| cache.outcome(path).is_some()) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the measurements did not finish");
}

#[tokio::test]
async fn two_requests_within_five_minutes_start_one_measurement() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let paths: Vec<PathBuf> = ["a", "b"].iter().map(|name| directory.path().join(name)).collect();
    for path in &paths {
        std::fs::create_dir_all(path)?;
    }
    let cache = std::sync::Arc::new(SizeCache::default());
    let first = Instant::now();

    let started_first = refresh(&cache, &paths, first);
    wait_for_outcomes(&cache, &paths).await;
    let started_again = refresh(&cache, &paths, first + Duration::from_secs(60));
    let started_late = refresh(&cache, &paths, first + REFRESH_EVERY + Duration::from_secs(1));

    assert_eq!((started_first, started_again, started_late), (2, 0, 2));
    Ok(())
}

#[tokio::test]
async fn a_failed_measurement_keeps_its_reason_and_a_removed_worktree_is_dropped()
-> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let present = directory.path().join("present");
    let missing = directory.path().join("missing");
    std::fs::create_dir_all(&present)?;
    let cache = std::sync::Arc::new(SizeCache::default());
    let first = Instant::now();

    refresh(&cache, &[present.clone(), missing.clone()], first);
    wait_for_outcomes(&cache, &[present.clone(), missing.clone()]).await;
    let failure = cache.outcome(&missing);
    refresh(&cache, std::slice::from_ref(&present), first + Duration::from_secs(1));

    assert!(matches!(failure, Some(Outcome::Failed(Failure::Unreadable))));
    assert!(
        cache.outcome(&missing).is_none(),
        "the slot of a removed worktree is dropped"
    );
    Ok(())
}

#[test]
fn a_measurement_in_progress_is_not_started_again_and_keeps_the_last_outcome() {
    let cache = SizeCache::default();
    let path = PathBuf::from("/home/example/worktrees/example/task-20261111-193000-aaaa");
    let started = Instant::now();
    assert!(cache.try_begin(&path, started));
    cache.finish(&path, Outcome::Failed(Failure::GitFailed));
    let later = started + REFRESH_EVERY + Duration::from_secs(1);

    assert!(cache.try_begin(&path, later));

    assert!(!cache.try_begin(&path, later + REFRESH_EVERY * 2), "one runs at a time");
    assert!(matches!(
        cache.outcome(&path),
        Some(Outcome::Failed(Failure::GitFailed))
    ));
}

#[test]
fn the_time_of_a_commit_takes_part_in_the_activity_order() {
    let root = PathBuf::from("/home/example");
    let row = |task: &str, change: i64, commit: Option<i64>| Row {
        path: worktree(&root, task),
        owner: Owner::Task(named(task, "example-1", TaskStatus::Done)),
        branch: Branch::NotACheckout,
        outcome: Some(Outcome::Measured(Measured {
            bytes: 0,
            last_change: Some(at(change)),
            last_commit: commit.map(at),
            at: Instant::now(),
        })),
    };
    let mut rows = vec![
        row("task-20261111-100001-chng", 300, None),
        row("task-20261111-100002-cmmt", 100, Some(500)),
    ];

    order(&mut rows);

    let first = rows.first().map(|row| row.path.clone());
    assert_eq!(first, Some(worktree(&root, "task-20261111-100002-cmmt")));
}

/// The page of `listing` with `now` unknown and the ages counted from `clock`.
fn page(listing: &Listing, clock: Instant) -> String {
    markup(listing, Zone::Utc, None, clock).to_string()
}

#[test]
fn the_page_shows_branch_times_age_and_the_marks_of_each_state() {
    let root = PathBuf::from("/home/example/worktrees");
    let measured_at = Instant::now();
    let row = |task: &str, branch: Branch, outcome: Option<Outcome>| Row {
        path: root.join("example").join(task),
        owner: Owner::Task(named(task, "example-1", TaskStatus::Done)),
        branch,
        outcome,
    };
    let listing = Listing {
        rows: vec![
            row(
                "task-20261111-100001-done",
                Branch::On("agents/x".to_owned()),
                Some(Outcome::Measured(Measured {
                    bytes: 4096,
                    last_change: Some(at(2_000_000)),
                    last_commit: Some(at(1_000_000)),
                    at: measured_at,
                })),
            ),
            row("task-20261111-100002-wait", Branch::Detached, None),
            row(
                "task-20261111-100003-fail",
                Branch::Unreadable(std::io::ErrorKind::PermissionDenied),
                Some(Outcome::Failed(Failure::GitTimedOut)),
            ),
        ],
        absent: vec![named("task-20261111-100004-gone", "example-1", TaskStatus::Running)],
        root: root.clone(),
    };

    let page = page(&listing, measured_at + Duration::from_secs(30));

    let done = row_of(&page, "task-20261111-100001-done");
    assert!(done.contains(">agents/x<"), "the branch is shown: {done}");
    assert!(
        done.contains(&Zone::Utc.stamp(at(1_000_000))),
        "the last commit is shown: {done}"
    );
    assert!(
        done.contains(&Zone::Utc.stamp(at(2_000_000))),
        "the last change is shown: {done}"
    );
    assert!(
        done.contains("4.0 KiB, measured 30 s ago"),
        "the size and its age: {done}"
    );
    assert!(row_of(&page, "task-20261111-100002-wait").contains("measuring"));
    assert!(row_of(&page, "task-20261111-100002-wait").contains(">detached<"));
    let failed = row_of(&page, "task-20261111-100003-fail");
    assert!(failed.contains("cannot be measured: git took too long"), "{failed}");
    assert!(failed.contains("unreadable: permission denied"), "{failed}");
    assert!(row_of(&page, "task-20261111-100004-gone").contains("not on disk"));
}

/// The text of the row of `task` in `page`, up to the end of that row.
fn row_of<'a>(page: &'a str, task: &str) -> &'a str {
    let start = page.find(&format!("data-worktree=\"{task}\"")).unwrap_or_default();
    let rest = page.get(start..).unwrap_or_default();
    rest.split("</tr>").next().unwrap_or_default()
}

#[test]
fn the_comparison_of_a_branch_is_the_compare_page_of_its_repository() {
    let slug: agent_runtime::github::RepoSlug = "octo/widgets".parse().unwrap();

    assert_eq!(
        super::compare_url(&slug, "agents/claude-1/task-1"),
        "https://github.com/octo/widgets/compare/main...agents/claude-1/task-1"
    );
}

/// The HTML of `listing` with links and unknown `now`, with ages counted from `clock`.
fn page_linked(listing: &Listing, clock: Instant, links: &Links) -> String {
    markup_linked(listing, Zone::Utc, None, clock, links).to_string()
}

#[test]
fn a_branch_on_a_worktree_has_a_diff_link() {
    let root = PathBuf::from("/home/example/worktrees");
    let measured_at = Instant::now();
    let listing = Listing {
        rows: vec![Row {
            path: root.join("example").join("task-20261111-100001-done"),
            owner: Owner::Task(named("task-20261111-100001-done", "example-1", TaskStatus::Done)),
            branch: Branch::On("agents/x".to_owned()),
            outcome: Some(Outcome::Measured(Measured {
                bytes: 0,
                last_change: None,
                last_commit: None,
                at: measured_at,
            })),
        }],
        absent: vec![],
        root: root.clone(),
    };
    let links = Links::new();

    let page = page_linked(&listing, measured_at, &links);
    let row = row_of(&page, "task-20261111-100001-done");

    assert!(
        row.contains("href=\"/diff/task-20261111-100001-done\""),
        "the branch has a diff link: {row}"
    );
    assert!(row.contains(">diff<"), "the diff link says diff: {row}");
}

#[test]
fn a_branch_that_is_pushed_has_both_diff_and_github_links() {
    let root = PathBuf::from("/home/example/worktrees");
    let measured_at = Instant::now();
    let task = "task-20261111-100002-pshd";
    let listing = Listing {
        rows: vec![Row {
            path: root.join("example").join(task),
            owner: Owner::Task(named(task, "example-1", TaskStatus::Done)),
            branch: Branch::On("agents/pushed".to_owned()),
            outcome: Some(Outcome::Measured(Measured {
                bytes: 0,
                last_change: None,
                last_commit: None,
                at: measured_at,
            })),
        }],
        absent: vec![],
        root: root.clone(),
    };
    let mut links = Links::new();
    links.insert(
        root.join("example").join(task),
        "https://github.com/octo/widgets/compare/main...agents/pushed".to_owned(),
    );

    let page = page_linked(&listing, measured_at, &links);
    let row = row_of(&page, task);

    assert!(
        row.contains("href=\"/diff/task-20261111-100002-pshd\""),
        "the branch has a diff link: {row}"
    );
    assert!(
        row.contains("href=\"https://github.com/octo/widgets/compare/main...agents/pushed\""),
        "the branch has a GitHub link: {row}"
    );
    assert!(row.contains(">GitHub<"), "the GitHub link says GitHub: {row}");
}

#[test]
fn the_branch_name_is_shown_as_text_not_a_link() {
    let root = PathBuf::from("/home/example/worktrees");
    let measured_at = Instant::now();
    let listing = Listing {
        rows: vec![Row {
            path: root.join("example").join("task-20261111-100001-done"),
            owner: Owner::Task(named("task-20261111-100001-done", "example-1", TaskStatus::Done)),
            branch: Branch::On("agents/x".to_owned()),
            outcome: Some(Outcome::Measured(Measured {
                bytes: 0,
                last_change: None,
                last_commit: None,
                at: measured_at,
            })),
        }],
        absent: vec![],
        root: root.clone(),
    };
    let links = Links::new();

    let page = page_linked(&listing, measured_at, &links);
    let row = row_of(&page, "task-20261111-100001-done");

    assert!(row.contains(">agents/x<"), "the branch name is shown as text: {row}");
}

#[test]
fn a_detached_worktree_has_no_links() {
    let root = PathBuf::from("/home/example/worktrees");
    let measured_at = Instant::now();
    let listing = Listing {
        rows: vec![Row {
            path: root.join("example").join("task-20261111-100003-deta"),
            owner: Owner::Task(named("task-20261111-100003-deta", "example-1", TaskStatus::Done)),
            branch: Branch::Detached,
            outcome: None,
        }],
        absent: vec![],
        root: root.clone(),
    };
    let links = Links::new();

    let page = page_linked(&listing, measured_at, &links);
    let row = row_of(&page, "task-20261111-100003-deta");

    assert!(
        !row.contains("href=\"/diff/\""),
        "a detached worktree has no diff link: {row}"
    );
    assert!(
        !row.contains(">GitHub<"),
        "a detached worktree has no GitHub link: {row}"
    );
    assert!(row.contains(">detached<"), "a detached worktree shows detached: {row}");
}

/// A home in a new temporary directory with the empty worktree directory `worktrees/widgets/<task>`.
fn home_with_worktree(task: &TaskId) -> Result<(tempfile::TempDir, Home), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    std::fs::create_dir_all(directory.path().join("worktrees").join("widgets").join(task.as_str()))?;
    let root = AbsolutePath::from_str(directory.path().to_str().ok_or("temp path is not UTF-8")?)?;
    let home = Home::new(&root);
    Ok((directory, home))
}

/// The error the diff page of `task` in `home` fails with when it runs `git`.
fn diff_failure(home: &Home, task: &TaskId, git: &GitCommand) -> Result<DiffError, Box<dyn std::error::Error>> {
    match diff_markup_with(home, task, git) {
        Ok(markup) => Err(format!("the diff was shown: {markup}").into()),
        Err(error) => Ok(error),
    }
}

#[test]
fn a_git_that_cannot_be_run_fails_the_diff_as_git_cannot_be_run() -> Result<(), Box<dyn std::error::Error>> {
    let task = TaskId::from_str("task-20261111-100012-llll")?;
    let (directory, home) = home_with_worktree(&task)?;
    let missing = GitCommand {
        program: directory.path().join("no-such-git").into_os_string(),
        timeout: Duration::from_secs(5),
    };

    let error = diff_failure(&home, &task, &missing)?;

    assert!(
        matches!(
            &error,
            DiffError::GitRun {
                source: MeasureError::Spawn { .. },
                ..
            }
        ),
        "{error:?}"
    );
    assert_eq!(error.failure(), Some(Failure::GitUnavailable));
    assert_eq!(Failure::GitUnavailable.text(), "git cannot be run");
    Ok(())
}

#[test]
fn a_git_that_takes_too_long_fails_the_diff_as_git_took_too_long() -> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::PermissionsExt as _;
    let task = TaskId::from_str("task-20261111-100013-mmmm")?;
    let (directory, home) = home_with_worktree(&task)?;
    let slow = directory.path().join("slow-git");
    std::fs::write(&slow, "#!/bin/sh\nexec sleep 10\n")?;
    std::fs::set_permissions(&slow, std::fs::Permissions::from_mode(0o755))?;
    let git = GitCommand {
        program: slow.into_os_string(),
        timeout: Duration::from_millis(100),
    };

    let error = diff_failure(&home, &task, &git)?;

    assert!(
        matches!(
            &error,
            DiffError::GitRun {
                source: MeasureError::GitTimeout { .. },
                ..
            }
        ),
        "{error:?}"
    );
    assert_eq!(error.failure(), Some(Failure::GitTimedOut));
    assert_eq!(Failure::GitTimedOut.text(), "git took too long");
    Ok(())
}

#[test]
fn a_capped_read_keeps_the_first_bytes_and_reads_the_rest() -> Result<(), Box<dyn std::error::Error>> {
    let mut output = std::io::Cursor::new(b"0123456789".to_vec());

    let kept = read_capped(&mut output, 4)?;

    assert_eq!(kept, b"0123");
    assert_eq!(output.position(), 10, "the rest is read, so the writer is not blocked");
    Ok(())
}

#[test]
fn a_capped_read_of_less_than_the_cap_keeps_everything() -> Result<(), Box<dyn std::error::Error>> {
    let mut output = std::io::Cursor::new(b"0123".to_vec());

    let kept = read_capped(&mut output, 10)?;

    assert_eq!(kept, b"0123");
    Ok(())
}
