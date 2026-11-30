//! HTTP contracts for the dashboard layout.

use super::*;
use axum::http::StatusCode;

/// Requests a route through a real, ephemeral loopback listener and joins the server.
async fn get(path: &str) -> (StatusCode, reqwest::header::HeaderMap, String) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(async move {
        axum::serve(listener, router())
            .with_graceful_shutdown(async { stopped.await.unwrap() })
            .await
            .unwrap();
    });
    let response = reqwest::get(format!("http://{address}{path}")).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let body = response.text().await.unwrap();
    stop.send(()).unwrap();
    task.await.unwrap();
    (status, headers, body)
}

#[tokio::test]
async fn the_start_page_has_the_menu_in_order() {
    let (status, headers, body) = get("/").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["content-type"], "text/html; charset=utf-8");
    let pages = [
        "/",
        "/teams",
        "/tasks",
        "/rounds",
        "/models",
        "/questions",
        "/worktrees",
        "/instances",
        "/demon-logs",
        "/bus-logs",
        "/info",
    ];
    let positions: Vec<_> = pages
        .iter()
        .map(|page| body.find(&format!("data-page=\"{page}\"")).expect("menu entry"))
        .collect();
    assert!(positions.windows(2).all(|pair| pair[0] < pair[1]));
    assert!(body.contains("id=\"dashboard\""));
    assert!(body.contains("id=\"questions-badge\""));
}

#[tokio::test]
async fn a_page_not_built_yet_is_404_with_the_layout() {
    for path in ["/teams", "/unknown", "/%3Cscript%3E"] {
        let (status, _, body) = get(path).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(body.contains("data-page=\"/teams\""));
        assert!(body.contains("This page comes in a later item"));
        assert!(!body.contains("<script>alert"));
    }
}
