//! The "Running now" section on `/`, above the current teams, and its independently requested fragment.

use agent_core::config::AbsolutePath;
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
async fn the_start_page_shows_running_now_after_the_gauges_and_before_current_teams()
-> Result<(), Box<dyn std::error::Error>> {
    let (_directory, home) = empty_home()?;
    let (status, html) = body(&home, "/").await?;
    assert_eq!(status, reqwest::StatusCode::OK);
    let gauges = html.find("<section id=\"gauges\"").ok_or("no gauges")?;
    let running = html.find("<section id=\"running-now\"").ok_or("no running now")?;
    let teams = html.find("<section id=\"current-teams\"").ok_or("no current teams")?;
    assert!(gauges < running && running < teams, "{gauges} {running} {teams}");
    assert!(html.contains("<h2>Running now</h2>"), "{html}");
    assert!(html.contains("<p>No model is running.</p>"), "{html}");
    Ok(())
}

#[tokio::test]
async fn the_fragment_is_the_section_with_its_refresh() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, home) = empty_home()?;
    let (status, html) = body(&home, "/fragment/running-now").await?;
    assert_eq!(status, reqwest::StatusCode::OK);
    assert!(html.starts_with("<section id=\"running-now\""), "{html}");
    assert!(html.contains("hx-get=\"/fragment/running-now\""), "{html}");
    assert!(html.contains("hx-trigger=\"sse:tick\""), "{html}");
    assert!(!html.contains("<!doctype html>"), "{html}");
    Ok(())
}
