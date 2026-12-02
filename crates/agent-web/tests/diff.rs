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

/// A home with a worktree `task-1` on branch `agents/stuff` that has one added and one removed line against `main`,
/// plus `task-3` (detached).
fn home_with_branched_worktree() -> Result<tempfile::TempDir, Box<dyn std::error::Error>> {
    let home = tempfile::tempdir()?;
    let repo = home.path().join("worktrees").join("widgets");
    let work = repo.join("task-1");
    std::fs::create_dir_all(&work)?;
    git(&work, &["init", "-q", "-b", "main"])?;
    std::fs::write(work.join("file.txt"), "line one\nline two\n")?;
    git(&work, &["add", "file.txt"])?;
    git(&work, &["commit", "-q", "-m", "Base"])?;
    let main_commit = String::from_utf8(
        Command::new("git")
            .current_dir(&work)
            .args(["rev-parse", "HEAD"])
            .output()?
            .stdout,
    )?
    .trim()
    .to_owned();
    git(&work, &["checkout", "-q", "-b", "agents/stuff"])?;
    std::fs::write(work.join("file.txt"), "line one\nline three\n")?;
    git(&work, &["add", "file.txt"])?;
    git(&work, &["commit", "-q", "-m", "Change line two to line three"])?;
    // Create a detached worktree task-3
    let detached = repo.join("task-3");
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
    let (status, body) = get(&home, "/diff/task-1").await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    // The file name appears in the stat.
    assert!(
        body.contains(">file.txt<"),
        "the stat names the file: {body}"
    );
    // An added line has class="add".
    assert!(
        body.contains("class=\"add\""),
        "the diff has an added line: {body}"
    );
    // A removed line has class="del".
    assert!(
        body.contains("class=\"del\""),
        "the diff has a removed line: {body}"
    );
    Ok(())
}

#[tokio::test]
async fn an_unknown_task_is_404() -> TestResult {
    let home = home_with_branched_worktree()?;
    let (status, body) = get(&home, "/diff/task-unknown").await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(
        body.contains("no worktree for task-unknown"),
        "the page says the task is unknown: {body}"
    );
    Ok(())
}

#[tokio::test]
async fn a_directory_with_no_main_branch_is_404() -> TestResult {
    let home = tempfile::tempdir()?;
    let repo = home.path().join("worktrees").join("widgets");
    let work = repo.join("task-no-main");
    std::fs::create_dir_all(&work)?;
    git(&work, &["init", "-q", "-b", "other"])?;
    git(&work, &["commit", "-q", "--allow-empty", "-m", "Only branch"])?;
    std::fs::write(
        home.path().join("state.json"),
        agent_core::state::State::new().to_json()?,
    )?;
    let (status, body) = get(&home, "/diff/task-no-main").await?;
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
    let work = repo.join("task-pushed");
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
        body.contains("href=\"/diff/task-pushed\""),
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
    let work = repo.join("task-local");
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
        body.contains("href=\"/diff/task-local\""),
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
    let work = repo.join("task-big");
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
    let (status, body) = get(&home, "/diff/task-big").await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        body.contains("diff cut at 2 MiB"),
        "the cut line is shown: {body}"
    );
    assert!(
        body.contains("1 file changed"),
        "the number of files changed is shown: {body}"
    );
    Ok(())
}
