//! The main page keeps the gauges and "Teams now"; the other sections live on `/activity`.

use agent_core::config::AbsolutePath;
use agent_core::state::State;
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

/// A home with no team: every section renders its empty state.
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
    std::fs::write(home.state_file(), State::new().to_json()?)?;
    Ok((directory, home))
}

#[tokio::test]
async fn the_main_page_holds_only_the_gauges_and_teams_now() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, home) = empty_home()?;
    let (status, html) = body(&home, "/").await?;
    assert_eq!(status, reqwest::StatusCode::OK);
    let gauges = html.find("id=\"gauges\"").ok_or("no gauges")?;
    let teams_now = html.find("id=\"teams-now\"").ok_or("no teams now")?;
    assert!(gauges < teams_now, "{gauges} {teams_now}");
    for moved in [
        "id=\"running-now\"",
        "id=\"current-teams\"",
        "id=\"current-pauses\"",
        "id=\"current-shifts\"",
        "id=\"current-actions\"",
    ] {
        assert!(!html.contains(moved), "{moved} must not be on the main page: {html}");
    }
    Ok(())
}

#[tokio::test]
async fn the_activity_page_holds_the_five_sections_in_order() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, home) = empty_home()?;
    let (status, html) = body(&home, "/activity").await?;
    assert_eq!(status, reqwest::StatusCode::OK);
    assert!(html.contains("<!doctype html>"), "{html}");
    let sections = [
        "id=\"running-now\"",
        "id=\"current-teams\"",
        "id=\"current-pauses\"",
        "id=\"current-shifts\"",
        "id=\"current-actions\"",
    ]
    .map(|id| html.find(id).ok_or_else(|| format!("no {id} on /activity: {html}")));
    let mut positions = Vec::new();
    for position in sections {
        positions.push(position?);
    }
    assert!(positions.windows(2).all(|pair| pair[0] < pair[1]), "{positions:?}");
    Ok(())
}

#[tokio::test]
async fn the_menu_has_activity_after_dashboard() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, home) = empty_home()?;
    let (status, html) = body(&home, "/").await?;
    assert_eq!(status, reqwest::StatusCode::OK);
    let dashboard = html.find("data-page=\"/\"").ok_or("no dashboard entry")?;
    let activity = html.find("data-page=\"/activity\"").ok_or("no activity entry")?;
    let teams = html.find("data-page=\"/teams\"").ok_or("no teams entry")?;
    assert!(
        dashboard < activity && activity < teams,
        "{dashboard} {activity} {teams}"
    );
    Ok(())
}
