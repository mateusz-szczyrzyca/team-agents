//! The Worktree fact of a task page: the size of the worktree of the newest run, measured in the background and shown
//! once the measurement is cached. The dashboard serves every request of a test, as the daemon does, so its
//! measurements are kept between the requests.

use std::error::Error;
use std::path::Path;
use std::str::FromStr;
use std::time::Duration;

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

/// The marker of the Worktree fact of the page: its size is shown in the element after the path.
const SIZE_MARKER: &str = "data-size-bytes=\"";

/// A home in a temporary directory holding the fixture state. When `worktree` is given, the history holds one run of
/// [`TASK`] whose worktree is that directory.
fn home_with_run(worktree: Option<&Path>) -> Result<tempfile::TempDir, Box<dyn Error>> {
    let directory = tempfile::tempdir()?;
    write_home(directory.path(), worktree)?;
    Ok(directory)
}

/// Writes the fixture state into `home` and, when `worktree` is given, one run of [`TASK`] whose worktree is that
/// directory.
fn write_home(home: &Path, worktree: Option<&Path>) -> Result<(), Box<dyn Error>> {
    std::fs::write(home.join("state.json"), FIXTURE)?;
    if let Some(worktree) = worktree {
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
            branch: BranchName::from_str("agents/codex-1/item-1-1")?,
            session: None,
        }))])?;
    }
    Ok(())
}

/// The values of the size marker of a page: the byte counts shown by the page, in the order of the page.
fn sizes_shown(body: &str) -> Vec<u64> {
    body.split(SIZE_MARKER)
        .skip(1)
        .filter_map(|rest| rest.split('"').next()?.parse::<u64>().ok())
        .collect()
}

/// Serves one dashboard on `directory` for the duration of `test`, which gets the address of the dashboard.
async fn with_dashboard<F, Fut>(directory: &Path, test: F) -> Result<(), Box<dyn Error>>
where
    F: FnOnce(String) -> Fut,
    Fut: std::future::Future<Output = Result<(), Box<dyn Error>>>,
{
    let root = AbsolutePath::from_str(directory.to_str().ok_or("temporary path is not UTF-8")?)?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let stop = std::sync::Arc::new(tokio::sync::Notify::new());
    let stopped = std::sync::Arc::clone(&stop);
    let server = tokio::spawn(async move {
        axum::serve(listener, agent_web::server::router_with_home(Home::new(&root)))
            .with_graceful_shutdown(async move { stopped.notified().await })
            .await
    });
    let result = test(format!("http://{address}")).await;
    stop.notify_one();
    server.await??;
    result
}

/// Requests `path` from the dashboard at `base` and returns the status and the body.
async fn get(base: &str, path: &str) -> Result<(StatusCode, String), Box<dyn Error>> {
    let response = reqwest::get(format!("{base}{path}")).await?;
    let status = response.status();
    Ok((status, response.text().await?))
}

#[tokio::test]
async fn the_worktree_fact_shows_measuring_then_the_size_of_the_worktree() -> Result<(), Box<dyn Error>> {
    let directory = tempfile::tempdir()?;
    let worktree = directory.path().join("worktree");
    std::fs::create_dir_all(&worktree)?;
    std::fs::write(worktree.join("file.bin"), vec![b'x'; 4096])?;
    let home = home_with_run(Some(&worktree))?;
    let url = format!("/task/{TASK}");

    with_dashboard(home.path(), |base| async move {
        // The first request starts the measurement in the background and must not wait for it.
        let (status, first) = get(&base, &url).await?;
        assert_eq!(status, StatusCode::OK);
        assert!(
            first.contains("(measuring…)"),
            "the first answer says that the size is being measured"
        );
        assert!(
            !first.contains(SIZE_MARKER),
            "no size is shown before the measurement is finished"
        );

        let mut shown = Vec::new();
        for _ in 0..100 {
            let (_, body) = get(&base, &url).await?;
            shown = sizes_shown(&body);
            if shown.iter().any(|bytes| *bytes >= 4096) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(
            shown.iter().any(|bytes| *bytes >= 4096),
            "the size of the worktree reaches the page within 10 s"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn the_worktree_fact_says_not_on_disk_when_the_directory_is_gone() -> Result<(), Box<dyn Error>> {
    let directory = tempfile::tempdir()?;
    let worktree = directory.path().join("deleted-worktree");
    let home = home_with_run(Some(&worktree))?;
    let url = format!("/task/{TASK}");

    with_dashboard(home.path(), |base| async move {
        let (status, body) = get(&base, &url).await?;
        assert_eq!(status, StatusCode::OK);
        assert!(
            body.contains("(not on disk)"),
            "a worktree that is gone is marked as not on disk"
        );
        assert!(
            !body.contains(SIZE_MARKER),
            "no size is shown for a directory that is not on disk"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn the_worktree_fact_is_none_without_a_size_when_the_task_has_not_run() -> Result<(), Box<dyn Error>> {
    let home = home_with_run(None)?;
    let url = format!("/task/{TASK}");

    with_dashboard(home.path(), |base| async move {
        let (status, body) = get(&base, &url).await?;
        assert_eq!(status, StatusCode::OK);
        assert!(
            body.contains("<dt>Worktree</dt><dd>none</dd>"),
            "a task that has not run has no worktree"
        );
        assert!(!body.contains(SIZE_MARKER), "no size is shown without a worktree");
        assert!(
            !body.contains("(not on disk)"),
            "no worktree means nothing to be on disk"
        );
        Ok(())
    })
    .await
}

/// The task of the fixture that has no run and no worktree of its own; its directory is an orphan of the worktrees page.
const ORPHAN: &str = "task-20261111-000000-zzzz";

#[tokio::test]
async fn the_worktrees_page_keeps_its_sizes_when_a_task_page_measures_its_worktree() -> Result<(), Box<dyn Error>> {
    let directory = tempfile::tempdir()?;
    let store = Home::new(&AbsolutePath::from_str(
        directory.path().to_str().ok_or("temporary path is not UTF-8")?,
    )?);
    let team_agents = "team-agents".parse()?;
    let orphan = store.worktree_dir(&team_agents, &ORPHAN.parse()?);
    std::fs::create_dir_all(&orphan)?;
    std::fs::write(orphan.join("big.txt"), vec![b'x'; 10 * 1024])?;
    let worktree = store.worktree_dir(&team_agents, &TASK.parse()?);
    std::fs::create_dir_all(&worktree)?;
    std::fs::write(worktree.join("file.bin"), vec![b'x'; 4096])?;
    write_home(directory.path(), Some(&worktree))?;

    with_dashboard(directory.path(), |base| async move {
        // The worktrees page measures the orphan; the answer shows its size once the measurement is cached.
        let mut orphan_shown = false;
        for _ in 0..100 {
            let (_, body) = get(&base, "/worktrees").await?;
            orphan_shown = body
                .split("data-bytes=\"")
                .skip(1)
                .filter_map(|rest| rest.split('"').next()?.parse::<u64>().ok())
                .any(|bytes| bytes >= 10 * 1024);
            if orphan_shown {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(orphan_shown, "the orphan's size reaches the worktrees page within 10 s");

        // The task page measures its own worktree; the orphan's measurement must survive that request.
        let (status, _) = get(&base, &format!("/task/{TASK}")).await?;
        assert_eq!(status, StatusCode::OK);
        let (_, body) = get(&base, "/worktrees").await?;
        let kept = body
            .split("data-bytes=\"")
            .skip(1)
            .filter_map(|rest| rest.split('"').next()?.parse::<u64>().ok())
            .any(|bytes| bytes >= 10 * 1024);
        assert!(
            kept,
            "the worktrees page still shows the size measured before the task page request"
        );
        Ok(())
    })
    .await
}
