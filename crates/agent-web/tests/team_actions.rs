//! The current model actions of one team on its page, and the fragment that refreshes them.

use agent_core::config::AbsolutePath;
use agent_core::state::{Crew, Member, MergeMode, Participant, State, TaskListText, Team};
use agent_runtime::store::Home;
use agent_web::server::router_with_home;

/// The team of the fixture.
const TEAM: &str = "team-20261111-193000-a1b2";

/// Answers `path` of a dashboard on `home` behind a loopback listener.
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

/// A home whose state holds one open team of one member, and no history file.
fn home_with_team() -> Result<(tempfile::TempDir, Home), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let home = Home::new(
        &directory
            .path()
            .to_str()
            .ok_or("non-UTF-8 temp path")?
            .parse::<AbsolutePath>()?,
    );
    std::fs::write(home.root().join("agents.toml"), "[web]\nlisten = \"127.0.0.1:8787\"\n")?;
    let member = Member::new(
        "task-20261111-193000-c3d4".parse()?,
        Participant::Normal("claude-1".parse()?),
    );
    let list = TaskListText::new("Short desc: Work\n\nWork.\n\n1. Work\n[ ] 1.1 Finish\n".to_owned())?;
    let team = Team::new(
        TEAM.parse()?,
        "example".parse()?,
        "2026-11-11T19:00:00Z".parse()?,
        MergeMode::NoMerge,
        list,
        Crew::solo(member)?,
    );
    let mut state = State::new();
    state.insert_team(team)?;
    std::fs::write(home.state_file(), state.to_json()?)?;
    Ok((directory, home))
}

#[tokio::test]
async fn the_team_page_shows_its_current_actions_refreshed_for_that_team() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, home) = home_with_team()?;
    let (status, html) = body(&home, &format!("/team/{TEAM}")).await?;
    assert_eq!(status, reqwest::StatusCode::OK);
    assert!(html.contains("id=\"current-actions\""), "{html}");
    assert!(
        html.contains(&format!("hx-get=\"/fragment/current-actions?team={TEAM}\"")),
        "{html}"
    );
    assert!(html.contains("hx-trigger=\"sse:tick\""), "{html}");
    Ok(())
}

#[tokio::test]
async fn the_fragment_of_one_team_keeps_its_team_in_the_refresh() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, home) = home_with_team()?;
    let (status, html) = body(&home, &format!("/fragment/current-actions?team={TEAM}")).await?;
    assert_eq!(status, reqwest::StatusCode::OK);
    assert!(!html.contains("<!doctype html>"), "{html}");
    assert!(
        html.contains(&format!("hx-get=\"/fragment/current-actions?team={TEAM}\"")),
        "{html}"
    );
    Ok(())
}

#[tokio::test]
async fn the_fragment_of_a_team_that_is_not_in_the_state_is_404() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, home) = home_with_team()?;
    for team in ["team-20261111-193000-zzzz", "not-a-team"] {
        let (status, _html) = body(&home, &format!("/fragment/current-actions?team={team}")).await?;
        assert_eq!(status, reqwest::StatusCode::NOT_FOUND, "{team}");
    }
    Ok(())
}
