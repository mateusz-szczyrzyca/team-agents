//! The branch of a worktree on the worktrees page links to GitHub's comparison with `main` once it is pushed.

use std::path::Path;
use std::process::Command;
use std::str::FromStr;

use agent_core::config::AbsolutePath;
use agent_runtime::store::Home;
use agent_web::server::router_with_home;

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

/// A home with the repository `widgets` (origin on GitHub): `task-1` on the branch `agents/pushed`, which origin has,
/// and `task-2`, a worktree of the same repository on `agents/local`, which origin has not.
fn home_with_worktrees() -> Result<tempfile::TempDir, Box<dyn std::error::Error>> {
    let home = tempfile::tempdir()?;
    let repo = home.path().join("worktrees").join("widgets");
    let first = repo.join("task-1");
    std::fs::create_dir_all(&first)?;
    git(&first, &["init", "-q", "-b", "main"])?;
    git(
        &first,
        &["remote", "add", "origin", "https://github.com/octo/widgets.git"],
    )?;
    git(&first, &["commit", "-q", "--allow-empty", "-m", "First commit"])?;
    git(&first, &["checkout", "-q", "-b", "agents/pushed"])?;
    git(&first, &["update-ref", "refs/remotes/origin/agents/pushed", "HEAD"])?;
    git(&first, &["worktree", "add", "-q", "-b", "agents/local", "../task-2"])?;
    std::fs::write(
        home.path().join("state.json"),
        agent_core::state::State::new().to_json()?,
    )?;
    Ok(home)
}

/// The worktrees page of a dashboard on `home`.
async fn worktrees_page(home: &tempfile::TempDir) -> Result<String, Box<dyn std::error::Error>> {
    let root = AbsolutePath::from_str(home.path().to_str().ok_or("temp path is not UTF-8")?)?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let server = tokio::spawn(async move { axum::serve(listener, router_with_home(Home::new(&root))).await });
    let body = reqwest::get(format!("http://{address}/worktrees"))
        .await?
        .text()
        .await?;
    server.abort();
    Ok(body)
}

#[tokio::test]
async fn a_pushed_branch_links_to_the_comparison_with_main_on_github() -> TestResult {
    let home = home_with_worktrees()?;
    let body = worktrees_page(&home).await?;
    assert!(
        body.contains("href=\"https://github.com/octo/widgets/compare/main...agents/pushed\""),
        "{body}"
    );
    Ok(())
}

#[tokio::test]
async fn a_branch_that_origin_has_not_is_plain_text() -> TestResult {
    let home = home_with_worktrees()?;
    let body = worktrees_page(&home).await?;
    assert!(body.contains(">agents/local<"), "{body}");
    assert!(!body.contains("compare/main...agents/local"), "{body}");
    Ok(())
}
