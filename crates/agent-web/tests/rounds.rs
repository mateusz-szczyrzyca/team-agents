//! The rounds list through the router of a home: the rows of the state, their order, and the page asked for.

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
async fn get(state: Option<&str>, path: &str) -> (StatusCode, String) {
    let directory = tempfile::tempdir().expect("temporary home");
    if let Some(state) = state {
        std::fs::write(directory.path().join("state.json"), state).expect("state file");
    }
    let root = AbsolutePath::from_str(directory.path().to_str().expect("UTF-8 path")).expect("absolute path");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("loopback listener");
    let address = listener.local_addr().expect("listener address");
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        axum::serve(listener, agent_web::server::router_with_home(Home::new(&root)))
            .with_graceful_shutdown(async {
                stopped.await.expect("test sends the shutdown");
            })
            .await
            .expect("server runs");
    });
    let response = reqwest::get(format!("http://{address}{path}")).await.expect("answer");
    let status = response.status();
    let body = response.text().await.expect("body");
    stop.send(()).expect("server is listening");
    server.await.expect("server task ends");
    (status, body)
}

/// The IDs of the rounds of a list page, in the order of the page.
fn rows(body: &str) -> Vec<&str> {
    body.split("data-round=\"")
        .skip(1)
        .filter_map(|rest| rest.split('"').next())
        .collect()
}

#[tokio::test]
async fn the_list_shows_the_open_round_first_and_the_closed_ones_newest_first() {
    let (status, body) = get(Some(FIXTURE), "/rounds").await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(rows(&body), vec![OPEN, LATEST_CLOSED, MIDDLE_CLOSED, OLDEST_CLOSED]);
}

#[tokio::test]
async fn a_page_number_that_is_not_a_number_shows_the_first_page() {
    let (status, body) = get(Some(FIXTURE), "/rounds?page=two").await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(rows(&body), vec![OPEN, LATEST_CLOSED, MIDDLE_CLOSED, OLDEST_CLOSED]);
}

#[tokio::test]
async fn a_home_without_state_lists_no_rounds() {
    let (status, body) = get(None, "/rounds").await;

    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("No rounds yet."));
    assert!(rows(&body).is_empty());
}
