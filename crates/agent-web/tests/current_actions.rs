//! The current model actions block on `/` and its independently requested fragment.

use agent_core::config::AbsolutePath;
use agent_core::state::{Crew, Member, MergeMode, Participant, State, TaskListText, Team};
use agent_runtime::store::Home;
use agent_web::server::router_with_home;

/// The same HTTP request path is used by the page and htmx.
async fn body(home: &Home, path: &str) -> Result<(reqwest::StatusCode, String), Box<dyn std::error::Error>> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let stop = std::sync::Arc::new(tokio::sync::Notify::new());
    let stopped = std::sync::Arc::clone(&stop);
    let router = router_with_home(home.clone());
    let server = tokio::spawn(async move {
        axum::serve(listener, router)
            .with_graceful_shutdown(async move { stopped.notified().await })
            .await
    });
    let response = reqwest::get(format!("http://{address}{path}")).await?;
    let status = response.status();
    let text = response.text().await?;
    stop.notify_one();
    server.await??;
    Ok((status, text))
}

/// A home with a state that has no team and no history file: nothing is running.
fn empty_home() -> Result<(tempfile::TempDir, Home), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let home = Home::new(
        &directory
            .path()
            .to_str()
            .ok_or("non-UTF-8 temp path")?
            .parse::<AbsolutePath>()?,
    );
    std::fs::write(home.root().join("agents.toml"), "[web]\nlisten = \"127.0.0.1:8787\"\n")?;
    std::fs::write(home.state_file(), agent_core::state::State::new().to_json()?)?;
    Ok((directory, home))
}

#[tokio::test]
async fn dashboard_and_fragment_have_the_current_actions_block_with_its_refresh()
-> Result<(), Box<dyn std::error::Error>> {
    let (_directory, home) = empty_home()?;
    for path in ["/activity", "/fragment/current-actions"] {
        let (status, html) = body(&home, path).await?;
        assert_eq!(status, reqwest::StatusCode::OK);
        assert!(html.contains("id=\"current-actions\""));
        assert!(html.contains("hx-get=\"/fragment/current-actions\""));
        assert!(html.contains("hx-trigger=\"sse:tick\""));
        assert!(!html.contains("data-run="));
        assert_eq!(html.contains("<!doctype html>"), path == "/activity");
    }
    Ok(())
}

#[tokio::test]
async fn an_empty_state_reads_no_history_and_creates_no_sidecar_files() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, home) = empty_home()?;
    let (status, _html) = body(&home, "/").await?;
    assert_eq!(status, reqwest::StatusCode::OK);
    assert!(!home.history_file().exists());
    assert!(!home.root().join("history.db-wal").exists());
    assert!(!home.root().join("history.db-shm").exists());
    Ok(())
}

/// A team of one open item, so that the block reads the history of its runs.
fn open_team() -> Result<Team, Box<dyn std::error::Error>> {
    let member = Member::new(
        "task-20261111-193000-c3d4".parse()?,
        Participant::Normal("claude-1".parse()?),
    );
    let list = TaskListText::new("Short desc: Work\n\nWork.\n\n1. Work\n[ ] 1.1 Finish\n".to_owned())?;
    Ok(Team::new(
        "team-20261111-193000-a1b2".parse()?,
        "example".parse()?,
        "2026-11-11T19:00:00Z".parse()?,
        MergeMode::NoMerge,
        list,
        Crew::solo(member)?,
    ))
}

#[tokio::test]
async fn an_unreadable_history_answers_ok_with_the_line_after_the_closed_list() -> Result<(), Box<dyn std::error::Error>>
{
    let (_directory, home) = empty_home()?;
    let mut state = State::new();
    state.insert_team(open_team()?)?;
    std::fs::write(home.state_file(), state.to_json()?)?;
    std::fs::write(home.history_file(), "this is not a SQLite database")?;
    let (status, html) = body(&home, "/fragment/current-actions").await?;
    assert_eq!(status, reqwest::StatusCode::OK);
    assert!(html.contains("</ul><p>history unavailable</p><p data-reason>"));
    assert!(html.ends_with("</p></section>"));
    Ok(())
}
