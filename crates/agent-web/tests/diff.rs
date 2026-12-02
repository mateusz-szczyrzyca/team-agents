//! The diff page: `GET /diff/<task>` shows the diff of a worktree against `main`.

use std::path::Path;
use std::process::Command;
use std::str::FromStr;

use agent_core::config::AbsolutePath;
use agent_runtime::store::Home;
use agent_web::server::router_with_home;
use axum::http::StatusCode;

/// The result of a test.
type TestResult = Result<(), Box<dyn std::error::Error>>;

/// Runs git with `arguments` in `dir`, with a fixed identity, and fails on a non-zero exit.
fn git(dir: &Path, arguments: &[&str]) -> TestResult {
    let status = Command::new("git")
        .current_dir(dir)
        .args(["-c", "user.name=Example", "-c", "user.email=agent@example.com"])
        .args(arguments)
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("git {arguments:?} failed in {}", dir.display()).into())
    }
}

/// Requests `path` from a dashboard on `home` through a real loopback listener.
async fn get(home: &tempfile::TempDir, path: &str) -> Result<(StatusCode, String), Box<dyn std::error::Error>> {
    let root = AbsolutePath::from_str(home.path().to_str().ok_or("temp path is not UTF-8")?)?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let stop = std::sync::Arc::new(tokio::sync::Notify::new());
    let stopped = std::sync::Arc::clone(&stop);
    let server = tokio::spawn(async move {
        axum::serve(listener, router_with_home(Home::new(&root)))
            .with_graceful_shutdown(async move { stopped.notified().await })
            .await
    });
    let response = reqwest::get(format!("http://{address}{path}")).await?;
    let status = response.status();
    let body = response.text().await?;
    stop.notify_one();
    server.await??;
    Ok((status, body))
}

/// A home with a worktree `task-20261111-100001-aaaa` on branch `agents/stuff` that has one added and one removed line against `main`,
/// plus `task-20261111-100003-cccc` (detached).
fn home_with_branched_worktree() -> Result<tempfile::TempDir, Box<dyn std::error::Error>> {
    let home = tempfile::tempdir()?;
    let repo = home.path().join("worktrees").join("widgets");
    let task_id = "task-20261111-100001-aaaa";
    let work = repo.join(task_id);
    std::fs::create_dir_all(&work)?;
    git(&work, &["init", "-q", "-b", "main"])?;
    std::fs::write(work.join("file.txt"), "line one\nline two\n")?;
    git(&work, &["add", "file.txt"])?;
    git(&work, &["commit", "-q", "-m", "Base"])?;
    git(&work, &["checkout", "-q", "-b", "agents/stuff"])?;
    std::fs::write(work.join("file.txt"), "line one\nline three\n")?;
    git(&work, &["add", "file.txt"])?;
    git(&work, &["commit", "-q", "-m", "Change line two to line three"])?;
    // Create a detached worktree.
    let det_id = "task-20261111-100003-cccc";
    let detached = repo.join(det_id);
    std::fs::create_dir_all(&detached)?;
    git(&detached, &["init", "-q", "-b", "main"])?;
    git(&detached, &["commit", "-q", "--allow-empty", "-m", "Detached commit"])?;
    git(&detached, &["checkout", "-q", "--detach", "HEAD"])?;
    std::fs::write(
        home.path().join("state.json"),
        agent_core::state::State::new().to_json()?,
    )?;
    Ok(home)
}

#[tokio::test]
async fn a_branch_with_added_and_removed_lines_shows_colored_spans() -> TestResult {
    let home = home_with_branched_worktree()?;
    let (status, body) = get(&home, "/diff/task-20261111-100001-aaaa").await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    // The file name appears in the stat.
    assert!(body.contains(">file.txt<"), "the stat names the file: {body}");
    // An added line has class="add".
    assert!(body.contains("class=\"add\""), "the diff has an added line: {body}");
    // A removed line has class="del".
    assert!(body.contains("class=\"del\""), "the diff has a removed line: {body}");
    Ok(())
}

#[tokio::test]
async fn an_unknown_task_is_404() -> TestResult {
    let home = home_with_branched_worktree()?;
    let (status, body) = get(&home, "/diff/task-20261111-235959-zzzz").await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(
        body.contains("no worktree for task-20261111-235959-zzzz"),
        "the page says the task is unknown: {body}"
    );
    Ok(())
}

#[tokio::test]
async fn a_directory_with_no_main_branch_is_404() -> TestResult {
    let home = tempfile::tempdir()?;
    let repo = home.path().join("worktrees").join("widgets");
    let work = repo.join("task-20261111-100002-bbbb");
    std::fs::create_dir_all(&work)?;
    git(&work, &["init", "-q", "-b", "other"])?;
    git(&work, &["commit", "-q", "--allow-empty", "-m", "Only branch"])?;
    std::fs::write(
        home.path().join("state.json"),
        agent_core::state::State::new().to_json()?,
    )?;
    let (status, body) = get(&home, "/diff/task-20261111-100002-bbbb").await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(
        body.contains("no branch main in widgets"),
        "the page names the repository: {body}"
    );
    Ok(())
}

#[tokio::test]
async fn a_pushed_branch_has_both_links_on_the_worktrees_page() -> TestResult {
    let home = tempfile::tempdir()?;
    let repo = home.path().join("worktrees").join("widgets");
    let task_id = "task-20261111-100004-dddd";
    let work = repo.join(task_id);
    std::fs::create_dir_all(&work)?;
    git(&work, &["init", "-q", "-b", "main"])?;
    git(
        &work,
        &["remote", "add", "origin", "https://github.com/octo/widgets.git"],
    )?;
    git(&work, &["commit", "-q", "--allow-empty", "-m", "First"])?;
    git(&work, &["checkout", "-q", "-b", "agents/pushed"])?;
    git(&work, &["update-ref", "refs/remotes/origin/agents/pushed", "HEAD"])?;
    std::fs::write(
        home.path().join("state.json"),
        agent_core::state::State::new().to_json()?,
    )?;
    let (status, body) = get(&home, "/worktrees").await?;
    assert_eq!(status, StatusCode::OK);
    // The diff link is there.
    assert!(
        body.contains(&format!("href=\"/diff/{task_id}\"")),
        "the pushed branch has a diff link: {body}"
    );
    // The GitHub link is there.
    assert!(
        body.contains("href=\"https://github.com/octo/widgets/compare/main...agents/pushed\""),
        "the pushed branch has a GitHub link: {body}"
    );
    Ok(())
}

#[tokio::test]
async fn a_local_branch_has_only_the_diff_link_on_the_worktrees_page() -> TestResult {
    let home = tempfile::tempdir()?;
    let repo = home.path().join("worktrees").join("widgets");
    let task_id = "task-20261111-100005-eeee";
    let work = repo.join(task_id);
    std::fs::create_dir_all(&work)?;
    git(&work, &["init", "-q", "-b", "main"])?;
    git(
        &work,
        &["remote", "add", "origin", "https://github.com/octo/widgets.git"],
    )?;
    git(&work, &["commit", "-q", "--allow-empty", "-m", "First"])?;
    git(&work, &["checkout", "-q", "-b", "agents/local"])?;
    std::fs::write(
        home.path().join("state.json"),
        agent_core::state::State::new().to_json()?,
    )?;
    let (status, body) = get(&home, "/worktrees").await?;
    assert_eq!(status, StatusCode::OK);
    // The diff link is there.
    assert!(
        body.contains(&format!("href=\"/diff/{task_id}\"")),
        "the local branch has a diff link: {body}"
    );
    // No GitHub comparison link.
    assert!(
        !body.contains("compare/main...agents/local"),
        "the local branch has no GitHub link: {body}"
    );
    Ok(())
}

/// Creates a 3 MiB file in a worktree (just over the 2 MiB diff limit).
fn home_with_large_diff() -> Result<tempfile::TempDir, Box<dyn std::error::Error>> {
    let home = tempfile::tempdir()?;
    let repo = home.path().join("worktrees").join("widgets");
    let task_id = "task-20261111-100006-ffff";
    let work = repo.join(task_id);
    std::fs::create_dir_all(&work)?;
    git(&work, &["init", "-q", "-b", "main"])?;
    std::fs::write(work.join("small.txt"), "base\n")?;
    git(&work, &["add", "small.txt"])?;
    git(&work, &["commit", "-q", "-m", "Base"])?;
    git(&work, &["checkout", "-q", "-b", "agents/big"])?;
    // Write a file larger than 2 MiB so the diff exceeds the limit.
    std::fs::write(work.join("big.bin"), vec![b'x'; 3 * 1024 * 1024])?;
    git(&work, &["add", "big.bin"])?;
    git(&work, &["commit", "-q", "-m", "Large file"])?;
    std::fs::write(
        home.path().join("state.json"),
        agent_core::state::State::new().to_json()?,
    )?;
    Ok(home)
}

#[tokio::test]
async fn a_diff_larger_than_2_mib_is_cut_and_shows_the_cut_line() -> TestResult {
    let home = home_with_large_diff()?;
    let (status, body) = get(&home, "/diff/task-20261111-100006-ffff").await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("diff cut at 2 MiB"), "the cut line is shown: {body}");
    assert!(
        body.contains("1 file changed"),
        "the number of files changed is shown: {body}"
    );
    Ok(())
}

#[tokio::test]
async fn a_task_id_that_is_not_one_is_404_with_no_worktree() -> TestResult {
    let home = home_with_branched_worktree()?;
    let (status, body) = get(&home, "/diff/not-a-task").await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(body.contains("no worktree for not-a-task"), "{body}");
    Ok(())
}

#[tokio::test]
async fn the_patch_has_exactly_one_added_and_one_removed_line_span() -> TestResult {
    let home = home_with_branched_worktree()?;
    let (status, body) = get(&home, "/diff/task-20261111-100001-aaaa").await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body.matches("<span class=\"add\">").count(), 1, "{body}");
    assert_eq!(body.matches("<span class=\"del\">").count(), 1, "{body}");
    assert!(body.contains("<span class=\"add\">+line three</span>"), "{body}");
    assert!(body.contains("<span class=\"del\">-line two</span>"), "{body}");
    assert!(
        body.contains("<span class=\"file\">diff --git a/file.txt b/file.txt</span>"),
        "{body}"
    );
    assert!(body.contains("<span class=\"hunk\">@@"), "{body}");
    assert!(body.contains("<pre id=\"diff-stat\">"), "{body}");
    assert!(body.contains("agents/stuff"), "the heading names the branch: {body}");
    Ok(())
}

#[tokio::test]
async fn the_cut_line_counts_the_files_of_the_stat() -> TestResult {
    let home = home_with_large_diff()?;
    let (status, body) = get(&home, "/diff/task-20261111-100006-ffff").await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("diff cut at 2 MiB: 1 files changed"), "{body}");
    Ok(())
}

#[tokio::test]
async fn a_failing_git_is_503_without_a_path() -> TestResult {
    let home = tempfile::tempdir()?;
    let work = home
        .path()
        .join("worktrees")
        .join("widgets")
        .join("task-20261111-100007-gggg");
    std::fs::create_dir_all(&work)?;
    git(&work, &["init", "-q", "-b", "main"])?;
    git(&work, &["commit", "-q", "--allow-empty", "-m", "Base"])?;
    // An unborn branch: `main` exists, `HEAD` names no commit, so `git diff main...HEAD` fails.
    git(&work, &["checkout", "-q", "--orphan", "agents/unborn"])?;
    std::fs::write(
        home.path().join("state.json"),
        agent_core::state::State::new().to_json()?,
    )?;
    let (status, body) = get(&home, "/diff/task-20261111-100007-gggg").await?;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert!(
        body.contains("git failed"),
        "the page names the kind of failure: {body}"
    );
    let root = home.path().to_str().ok_or("temp path is not UTF-8")?;
    assert!(!body.contains(root), "the page names no path: {body}");
    Ok(())
}

#[tokio::test]
async fn a_detached_worktree_has_no_links_on_the_worktrees_page() -> TestResult {
    let home = home_with_branched_worktree()?;
    let (status, body) = get(&home, "/worktrees").await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("href=\"/diff/task-20261111-100001-aaaa\""), "{body}");
    assert!(!body.contains("/diff/task-20261111-100003-cccc"), "{body}");
    Ok(())
}

#[tokio::test]
async fn the_stylesheet_colours_the_lines_of_the_diff() -> TestResult {
    let home = home_with_branched_worktree()?;
    let (status, css) = get(&home, "/static/app.css").await?;
    assert_eq!(status, StatusCode::OK, "{css}");
    for selector in ["#diff .add", "#diff .del", "#diff .hunk", "#diff .file"] {
        assert!(css.contains(selector), "{selector} has a rule: {css}");
    }
    assert!(css.contains("overflow-x: auto"), "{css}");
    Ok(())
}
