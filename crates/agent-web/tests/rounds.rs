//! The rounds list through the router of a home: the rows of the state, their order, and the page asked for.

use std::error::Error;
use std::str::FromStr;

use agent_core::config::AbsolutePath;
use agent_runtime::store::Home;
use axum::http::StatusCode;

/// The state of the team pages: four rounds, one of them open.
const FIXTURE: &str = include_str!("fixtures/state-teams.json");

const OPEN: &str = "round-20261111-193900-p7w3";
const LATEST_CLOSED: &str = "round-20261111-200000-q9z1";
const MIDDLE_CLOSED: &str = "round-20261111-194500-c3d5";
const OLDEST_CLOSED: &str = "round-20261111-193005-m4k2";

/// Serves the router of a new home whose state file is `state` (no state file when `None`), requests `path` from it
/// and returns the status and the body of the answer.
async fn get(state: Option<&str>, path: &str) -> Result<(StatusCode, String), Box<dyn Error>> {
    let directory = tempfile::tempdir()?;
    if let Some(state) = state {
        std::fs::write(directory.path().join("state.json"), state)?;
    }
    let root = AbsolutePath::from_str(directory.path().to_str().ok_or("temporary path is not UTF-8")?)?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        axum::serve(listener, agent_web::server::router_with_home(Home::new(&root)))
            .with_graceful_shutdown(async {
                // The test sends the shutdown; a dropped sender ends the server too.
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

/// The IDs of the rounds of a list page, in the order of the page.
fn rows(body: &str) -> Vec<&str> {
    body.split("data-round=\"")
        .skip(1)
        .filter_map(|rest| rest.split('"').next())
        .collect()
}

#[tokio::test]
async fn the_list_shows_the_open_round_first_and_the_closed_ones_newest_first() -> Result<(), Box<dyn Error>> {
    let (status, body) = get(Some(FIXTURE), "/rounds").await?;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(rows(&body), vec![OPEN, LATEST_CLOSED, MIDDLE_CLOSED, OLDEST_CLOSED]);
    Ok(())
}

#[tokio::test]
async fn a_page_number_that_is_not_a_number_shows_the_first_page() -> Result<(), Box<dyn Error>> {
    let (status, body) = get(Some(FIXTURE), "/rounds?page=two").await?;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(rows(&body), vec![OPEN, LATEST_CLOSED, MIDDLE_CLOSED, OLDEST_CLOSED]);
    Ok(())
}

#[tokio::test]
async fn a_home_without_state_lists_no_rounds() -> Result<(), Box<dyn Error>> {
    let (status, body) = get(None, "/rounds").await?;

    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("No rounds yet."));
    assert_eq!(rows(&body), Vec::<&str>::new());
    Ok(())
}
