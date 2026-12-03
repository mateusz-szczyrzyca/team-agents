//! The worktrees page over HTTP, with a temporary home holding the fixture state and worktrees on disk.

use std::str::FromStr;
use std::time::Duration;

use agent_core::config::AbsolutePath;
use agent_runtime::store::Home;
use agent_web::server::router_with_home;
use axum::http::StatusCode;

/// The fixture state teams, as the daemon wrote them: the team `team-20261111-193000-a1b2` works on `team-agents`.
const FIXTURE: &str = include_str!("fixtures/state-teams.json");

/// The task of the fixture that has a worktree on disk in these tests.
const NAMED_TASK: &str = "task-20261111-193001-k3x9";

/// A directory of `team-agents` that no task of the state names.
const ORPHAN_TASK: &str = "task-20261111-000000-zzzz";

/// A home holding the fixture state and the two worktrees on disk: the named one and an orphan.
fn home() -> Result<tempfile::TempDir, Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    std::fs::write(directory.path().join("state.json"), FIXTURE)?;
    let root = AbsolutePath::from_str(directory.path().to_str().ok_or("temp path is not UTF-8")?)?;
    let store = Home::new(&root);
    std::fs::create_dir_all(store.worktree_dir(&"team-agents".parse()?, &NAMED_TASK.parse()?))?;
    std::fs::create_dir_all(store.worktree_dir(&"team-agents".parse()?, &ORPHAN_TASK.parse()?))?;
    Ok(directory)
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

#[tokio::test]
async fn the_page_lists_the_named_worktree_and_marks_the_orphan() -> Result<(), Box<dyn std::error::Error>> {
    let directory = home()?;
    let (status, body) = get(&directory, "/worktrees").await?;
    assert_eq!(status, StatusCode::OK);
    assert!(
        body.contains(&format!("data-worktree=\"{NAMED_TASK}\"")),
        "the named worktree has a row"
    );
    assert!(
        body.contains(&format!("data-worktree=\"{ORPHAN_TASK}\"")),
        "the orphan has a row"
    );
    let named_row = body
        .split("data-worktree=\"")
        .find(|part| part.starts_with(NAMED_TASK))
        .unwrap_or_default();
    assert!(
        named_row.contains("data-orphan=\"no\""),
        "a worktree of a named task is not an orphan"
    );
    let orphan_row = body
        .split("data-worktree=\"")
        .find(|part| part.starts_with(ORPHAN_TASK))
        .unwrap_or_default();
    assert!(
        orphan_row.contains("data-orphan=\"yes\""),
        "a worktree no task names is an orphan"
    );
    assert!(body.contains("href=\"/model/"), "the agent of a row links to its page");
    Ok(())
}

#[tokio::test]
async fn the_size_of_a_worktree_is_shown_once_it_is_measured() -> Result<(), Box<dyn std::error::Error>> {
    let directory = home()?;
    let root = AbsolutePath::from_str(directory.path().to_str().ok_or("temp path is not UTF-8")?)?;
    let store = Home::new(&root);
    std::fs::write(
        store
            .worktree_dir(&"team-agents".parse()?, &NAMED_TASK.parse()?)
            .join("big.txt"),
        vec![b'x'; 10 * 1024],
    )?;

    // One dashboard serves every request, as the daemon does: its measurements are cached for the whole run.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let stop = std::sync::Arc::new(tokio::sync::Notify::new());
    let stopped = std::sync::Arc::clone(&stop);
    let server = tokio::spawn(async move {
        axum::serve(listener, router_with_home(Home::new(&root)))
            .with_graceful_shutdown(async move { stopped.notified().await })
            .await
    });
    let url = format!("http://{address}/worktrees");
    let result = async {
        // The first request starts the measurement in the background; the page shows the size once it is cached.
        reqwest::get(&url).await?.text().await?;
        let mut shown = false;
        for _ in 0..100 {
            let body = reqwest::get(&url).await?.text().await?;
            shown = body.split("data-bytes=\"").skip(1).any(|part| {
                part.split('"')
                    .next()
                    .and_then(|number| number.parse::<u64>().ok())
                    .is_some_and(|bytes| bytes >= 10 * 1024)
            });
            if shown {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        Ok::<bool, Box<dyn std::error::Error>>(shown)
    }
    .await;
    stop.notify_one();
    server.await??;
    assert!(result?, "the size of the worktree reaches the page within 10 s");
    Ok(())
}

/// The HTML of the row of `task` in a worktrees page: from its `<tr>` to the end of the row.
fn row_of<'a>(body: &'a str, task: &str) -> &'a str {
    body.split("<tr data-worktree=\"")
        .find(|part| part.starts_with(task))
        .and_then(|part| part.split("</tr>").next())
        .unwrap_or_default()
}

#[tokio::test]
async fn an_orphan_row_says_orphan_in_its_path_cell() -> Result<(), Box<dyn std::error::Error>> {
    let directory = home()?;
    let (status, body) = get(&directory, "/worktrees").await?;
    assert_eq!(status, StatusCode::OK);
    assert!(
        row_of(&body, ORPHAN_TASK).contains("data-mark=\"orphan\""),
        "the orphan says so on the page"
    );
    assert!(
        !row_of(&body, NAMED_TASK).contains("data-mark=\"orphan\""),
        "a named worktree does not"
    );
    Ok(())
}

#[tokio::test]
async fn the_header_names_the_columns_in_the_order_of_the_cells() -> Result<(), Box<dyn std::error::Error>> {
    let directory = home()?;
    let (_, body) = get(&directory, "/worktrees").await?;
    // The same nine columns, in the same order, in the header and in every row.
    let header = "<th>Path</th><th>Task</th><th>Agent</th><th>Team</th><th>Task state</th><th>Branch</th><th>Last commit</th><th>Last change</th><th>Size</th>";
    assert!(
        body.contains(header),
        "the header lists the columns in the order of the cells"
    );
    let row = row_of(&body, NAMED_TASK);
    let labels = [
        "Task",
        "Agent",
        "Team",
        "Task state",
        "Branch",
        "Last commit",
        "Last change",
        "Size",
    ];
    let positions: Vec<usize> = labels
        .iter()
        .map(|label| row.find(&format!("data-label=\"{label}\"")).unwrap_or(usize::MAX))
        .collect();
    assert!(
        positions.windows(2).all(|pair| pair[0] < pair[1]),
        "the cells follow the header: {positions:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_task_that_is_over_says_closed_in_its_row() -> Result<(), Box<dyn std::error::Error>> {
    let directory = home()?;
    let (_, body) = get(&directory, "/worktrees").await?;
    // The fixture's stopped member of the closed team: its task is over.
    let row = row_of(&body, "task-20261111-193031-k3x9");
    assert!(
        row.contains("<span class=\"state\" data-state-word=\"stopped\">stopped</span> (closed)"),
        "a stopped task is over and says so in its row"
    );
    let running = row_of(&body, "task-20261111-193002-k3x9");
    assert!(!running.contains("(closed)"), "a task that is not over does not say so");
    Ok(())
}
