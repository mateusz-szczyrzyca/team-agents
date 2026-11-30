//! The teams pages over HTTP, with a temporary home holding the fixture state.

use std::str::FromStr;

use agent_core::config::AbsolutePath;
use agent_runtime::store::Home;
use agent_web::server::router_with_home;
use axum::http::StatusCode;

/// The fixture state teams, as the daemon wrote them.
const FIXTURE: &str = include_str!("fixtures/state-teams.json");

/// A home holding `state` as its state file, or no state file when `state` is `None`.
fn home(state: Option<&str>) -> Result<tempfile::TempDir, Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    if let Some(state) = state {
        std::fs::write(directory.path().join("state.json"), state)?;
    }
    Ok(directory)
}

/// Requests `path` from a dashboard on `home` through a real loopback listener.
async fn get(home: &tempfile::TempDir, path: &str) -> Result<(StatusCode, String), Box<dyn std::error::Error>> {
    let root = AbsolutePath::from_str(home.path().to_str().ok_or("temp path is not UTF-8")?)?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        axum::serve(listener, router_with_home(Home::new(&root)))
            .with_graceful_shutdown(async {
                stopped.await.expect("test sends shutdown");
            })
            .await
    });
    let response = reqwest::get(format!("http://{address}{path}")).await?;
    let status = response.status();
    let body = response.text().await?;
    stop.send(()).map_err(|_| "server stopped early")?;
    server.await??;
    Ok((status, body))
}

#[tokio::test]
async fn the_teams_page_lists_the_teams_of_the_state() -> Result<(), Box<dyn std::error::Error>> {
    let directory = home(Some(FIXTURE))?;
    let (status, body) = get(&directory, "/teams").await?;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("data-team=\"team-20261111-193000-a1b2\""));
    assert!(body.contains("data-team=\"team-20261111-200000-e5f6\""));
    Ok(())
}

#[tokio::test]
async fn a_known_team_is_200_and_an_unknown_one_is_404() -> Result<(), Box<dyn std::error::Error>> {
    let directory = home(Some(FIXTURE))?;
    let (known, body) = get(&directory, "/team/team-20261111-193000-a1b2").await?;
    assert_eq!(known, StatusCode::OK);
    assert!(body.contains("data-team-page=\"team-20261111-193000-a1b2\""));
    let (unknown, body) = get(&directory, "/team/team-20261111-000000-zzzz").await?;
    assert_eq!(unknown, StatusCode::NOT_FOUND);
    assert!(body.contains("data-page=\"/teams\""));
    Ok(())
}

#[tokio::test]
async fn a_home_without_a_state_file_has_an_empty_list() -> Result<(), Box<dyn std::error::Error>> {
    let directory = home(None)?;
    let (status, body) = get(&directory, "/teams").await?;
    assert_eq!(status, StatusCode::OK);
    assert!(!body.contains("data-team="));
    Ok(())
}
