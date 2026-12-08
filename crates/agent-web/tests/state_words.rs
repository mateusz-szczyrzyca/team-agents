//! Handler tests verifying that every dashboard page renders task state and team activity words through `state_word`.

use std::error::Error;
use std::path::Path;
use std::str::FromStr;

use agent_core::config::AbsolutePath;
use agent_runtime::store::Home;
use axum::http::StatusCode;

/// Fixture state with running, waiting, queued, questions, done and stopped tasks.
const FIXTURE: &str = include_str!("fixtures/state-teams.json");

/// Minimal configuration declaring `codex-1` so `/model/codex-1` renders its tasks.
const CONFIG: &str = r#"
[agents.codex-1]
cli = "codex"
model = "gpt-5"

[tiers]
normal = ["codex-1"]
"#;

const OPEN_TEAM: &str = "team-20261111-193000-a1b2";
const RUNNING_TASK: &str = "task-20261111-193002-k3x9";

/// Creates a temporary home populated with the teams fixture and model configuration.
fn fixture_home() -> Result<tempfile::TempDir, Box<dyn Error>> {
    let directory = tempfile::tempdir()?;
    std::fs::write(directory.path().join("state.json"), FIXTURE)?;
    std::fs::write(directory.path().join("agents.toml"), CONFIG)?;
    Ok(directory)
}

/// Serves `agent_web`'s router for `directory`, requests `path`, and returns its status and body.
async fn get(directory: &Path, path: &str) -> Result<(StatusCode, String), Box<dyn Error>> {
    let root = AbsolutePath::from_str(directory.to_str().ok_or("temporary path is not UTF-8")?)?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        axum::serve(listener, agent_web::server::router_with_home(Home::new(&root)))
            .with_graceful_shutdown(async {
                // The test triggers shutdown; a dropped sender ends the server too.
                stopped.await.unwrap_or(());
            })
            .await
    });
    let answer = async {
        let response = reqwest::get(format!("http://{address}{path}")).await?;
        let status = response.status();
        let body = response.text().await?;
        Ok::<_, Box<dyn Error>>((status, body))
    }
    .await;
    stop.send(()).map_err(|()| "the server stopped before the test ended")?;
    server.await??;
    answer
}

/// Expected `state_word` span for `word`.
fn span(word: &str) -> String {
    format!("<span class=\"state\" data-state-word=\"{word}\">{word}</span>")
}

#[tokio::test]
async fn dashboard_wraps_team_activity_in_state_word() -> Result<(), Box<dyn Error>> {
    let home = fixture_home()?;
    let (status, body) = get(home.path(), "/activity").await?;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains(&span("running")), "running team activity missing: {body}");
    assert!(body.contains(&span("asking")), "asking team activity missing: {body}");
    Ok(())
}

#[tokio::test]
async fn teams_page_wraps_activity_and_item_counts_in_state_word() -> Result<(), Box<dyn Error>> {
    let home = fixture_home()?;
    let (status, body) = get(home.path(), "/teams").await?;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains(&span("running")), "running team activity missing: {body}");
    assert!(body.contains(&span("done")), "done item count word missing: {body}");
    Ok(())
}

#[tokio::test]
async fn team_page_wraps_member_and_item_statuses_in_state_word() -> Result<(), Box<dyn Error>> {
    let home = fixture_home()?;
    let (status, body) = get(home.path(), &format!("/team/{OPEN_TEAM}")).await?;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains(&span("running")), "running member status missing: {body}");
    assert!(body.contains(&span("waiting")), "waiting member status missing: {body}");
    assert!(body.contains(&span("queued")), "queued member status missing: {body}");
    assert!(body.contains(&span("done")), "done item status missing: {body}");
    Ok(())
}

#[tokio::test]
async fn tasks_page_wraps_task_states_in_state_word() -> Result<(), Box<dyn Error>> {
    let home = fixture_home()?;
    let (status, body) = get(home.path(), "/tasks").await?;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains(&span("running")), "running task state missing: {body}");
    assert!(body.contains(&span("waiting")), "waiting task state missing: {body}");
    assert!(body.contains(&span("queued")), "queued task state missing: {body}");
    assert!(
        body.contains(&span("questions")),
        "questions task state missing: {body}"
    );
    Ok(())
}

#[tokio::test]
async fn task_page_wraps_task_state_in_state_word() -> Result<(), Box<dyn Error>> {
    let home = fixture_home()?;
    let (status, body) = get(home.path(), &format!("/task/{RUNNING_TASK}")).await?;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains(&span("running")), "task state missing: {body}");
    Ok(())
}

#[tokio::test]
async fn worktrees_page_wraps_task_state_in_state_word() -> Result<(), Box<dyn Error>> {
    let home = fixture_home()?;
    let (status, body) = get(home.path(), "/worktrees").await?;
    assert_eq!(status, StatusCode::OK);
    assert!(
        body.contains(&span("running")),
        "running worktree state missing: {body}"
    );
    assert!(
        body.contains(&span("stopped")),
        "stopped worktree state missing: {body}"
    );
    Ok(())
}

#[tokio::test]
async fn model_page_wraps_task_status_in_state_word() -> Result<(), Box<dyn Error>> {
    let home = fixture_home()?;
    let (status, body) = get(home.path(), "/model/codex-1").await?;
    assert_eq!(status, StatusCode::OK);
    assert!(
        body.contains(&span("running")),
        "running model task status missing: {body}"
    );
    assert!(
        body.contains(&span("stopped")),
        "stopped model task status missing: {body}"
    );
    Ok(())
}
