//! The Branch fact of a task page links to the diff of the task's worktree with `main` and, when origin has the branch,
//! to GitHub's comparison. The pages come from a dashboard on a temporary home, as the daemon serves them.

use std::error::Error;
use std::path::Path;
use std::process::Command;
use std::str::FromStr;

use agent_core::config::AbsolutePath;
use agent_core::history::{AgentIdentity, MaxTextBytes, Record, RunStart, RunWhy};
use agent_core::ids::{BranchName, ItemId, RoundId, RunId, TaskId, TeamId};
use agent_core::kinds::{CliKind, Role, Tier};
use agent_runtime::history::{HistoryDb, Store};
use agent_runtime::store::Home;
use axum::http::StatusCode;

/// The state of the team pages: the coordinator of the team is the task the tests look at.
const FIXTURE: &str = include_str!("fixtures/state-teams.json");

/// The team of the fixture.
const TEAM: &str = "team-20261111-193000-a1b2";

/// The task of the fixture the tests show; it has no run unless a test writes one.
const TASK: &str = "task-20261111-193001-k3x9";

/// The round the run of the test belongs to.
const ROUND: &str = "round-20261111-193900-p7w3";

/// The result of a test.
type TestResult = Result<(), Box<dyn Error>>;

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

/// Writes the fixture state into `home` and one run of [`TASK`] in `worktree` on `branch`.
fn write_home(home: &Path, worktree: &Path, branch: &str) -> TestResult {
    std::fs::write(home.join("state.json"), FIXTURE)?;
    let mut db = HistoryDb::open(&home.join("history.db"), MaxTextBytes::default())?;
    db.write(&[Record::Run(Box::new(RunStart {
        run: RunId::from_str("run-20261111-190100-0001")?,
        team: TeamId::from_str(TEAM)?,
        task: TaskId::from_str(TASK)?,
        at: "2026-11-11T19:01:00Z".parse()?,
        agent: AgentIdentity {
            name: "codex-1".to_owned(),
            tier: Tier::Normal,
            cli: CliKind::Codex,
            model: None,
        },
        role: Role::Member,
        rounds: vec![RoundId::from_str(ROUND)?],
        why: RunWhy::Item {
            item: ItemId::from_str("1.1")?,
        },
        prompt: "the prompt of the run".to_owned(),
        worktree: AbsolutePath::from_str(worktree.to_str().ok_or("temporary path is not UTF-8")?)?,
        branch: BranchName::from_str(branch)?,
        session: None,
    }))])?;
    Ok(())
}

/// A home whose repository `widgets` has origin on GitHub: the worktree `task-1` is on `agents/pushed`, which origin
/// has, and `task-2` on `agents/local`, which origin has not. The run of the task is in the worktree `worktree` on
/// `branch`, both given relative to `widgets`.
fn home_on_github(worktree: &str, branch: &str) -> Result<tempfile::TempDir, Box<dyn Error>> {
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
    write_home(home.path(), &repo.join(worktree), branch)?;
    Ok(home)
}

/// A home whose run of the task is in `worktree`, a directory that need not exist.
fn home_with_worktree(worktree: &Path) -> Result<tempfile::TempDir, Box<dyn Error>> {
    let home = tempfile::tempdir()?;
    write_home(home.path(), worktree, "agents/codex-1/item-1-1")?;
    Ok(home)
}

/// Serves one dashboard on `home` for the duration of `test`, which gets the address of the dashboard.
async fn with_dashboard<F, Fut>(home: &Path, test: F) -> TestResult
where
    F: FnOnce(String) -> Fut,
    Fut: std::future::Future<Output = TestResult>,
{
    let root = AbsolutePath::from_str(home.to_str().ok_or("temporary path is not UTF-8")?)?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let server =
        tokio::spawn(async move { axum::serve(listener, agent_web::server::router_with_home(Home::new(&root))).await });
    let result = test(format!("http://{address}")).await;
    server.abort();
    result
}

/// Requests `path` from the dashboard at `base` and returns the status and the body.
async fn get(base: &str, path: &str) -> Result<(StatusCode, String), Box<dyn Error>> {
    let response = reqwest::get(format!("{base}{path}")).await?;
    let status = response.status();
    Ok((status, response.text().await?))
}

/// A home whose run of the task is in the repository `widgets` under `worktrees/`, in the directory the diff page looks
/// for: the one named after the task, on a branch that is one commit ahead of `main`.
fn home_with_diffable_worktree() -> Result<tempfile::TempDir, Box<dyn Error>> {
    let home = tempfile::tempdir()?;
    let worktree = home.path().join("worktrees").join("widgets").join(TASK);
    std::fs::create_dir_all(&worktree)?;
    git(&worktree, &["init", "-q", "-b", "main"])?;
    git(&worktree, &["commit", "-q", "--allow-empty", "-m", "Base"])?;
    git(&worktree, &["checkout", "-q", "-b", "agents/codex-1/item-1-1"])?;
    git(&worktree, &["commit", "-q", "--allow-empty", "-m", "Change"])?;
    write_home(home.path(), &worktree, "agents/codex-1/item-1-1")?;
    Ok(home)
}

#[tokio::test]
async fn the_branch_fact_links_to_the_diff_of_the_task_and_that_page_answers() -> TestResult {
    let home = home_with_diffable_worktree()?;

    with_dashboard(home.path(), |base| async move {
        let (status, body) = get(&base, &format!("/task/{TASK}")).await?;
        assert_eq!(status, StatusCode::OK);
        assert!(
            body.contains(&format!(" <a href=\"/diff/{TASK}\">diff to main</a>")),
            "the Branch fact links to the diff of the task: {body}"
        );
        let (status, _) = get(&base, &format!("/diff/{TASK}")).await?;
        assert_eq!(status, StatusCode::OK, "the linked diff page answers");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn the_branch_fact_has_no_diff_link_when_the_worktree_is_gone() -> TestResult {
    let directory = tempfile::tempdir()?;
    let home = home_with_worktree(&directory.path().join("deleted-worktree"))?;

    with_dashboard(home.path(), |base| async move {
        let (status, body) = get(&base, &format!("/task/{TASK}")).await?;
        assert_eq!(status, StatusCode::OK);
        assert!(!body.contains("diff to main"), "no diff link for a deleted worktree");
        assert!(!body.contains("on GitHub"), "no GitHub link for a deleted worktree");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn the_branch_fact_links_to_github_when_origin_has_the_branch() -> TestResult {
    let home = home_on_github("task-1", "agents/pushed")?;

    with_dashboard(home.path(), |base| async move {
        let (status, body) = get(&base, &format!("/task/{TASK}")).await?;
        assert_eq!(status, StatusCode::OK);
        assert!(
            body.contains(" <a href=\"https://github.com/octo/widgets/compare/main...agents/pushed\">on GitHub</a>"),
            "the Branch fact links to the comparison on GitHub: {body}"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn the_branch_fact_has_no_github_link_when_origin_has_not_the_branch() -> TestResult {
    let home = home_on_github("task-2", "agents/local")?;

    with_dashboard(home.path(), |base| async move {
        let (status, body) = get(&base, &format!("/task/{TASK}")).await?;
        assert_eq!(status, StatusCode::OK);
        assert!(
            body.contains("diff to main"),
            "the worktree is on disk, so the diff link stays: {body}"
        );
        assert!(
            !body.contains("on GitHub"),
            "a branch that origin has not has no GitHub link: {body}"
        );
        Ok(())
    })
    .await
}
