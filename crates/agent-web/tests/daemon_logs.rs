//! The daemon log page through the router of a home: the order, the filters, the paging, the live fragment and the
//! answers when the history is missing or cannot be read.

use std::collections::BTreeMap;
use std::error::Error;
use std::path::Path;
use std::str::FromStr;

use agent_core::config::AbsolutePath;
use agent_core::history::{Cut, MaxTextBytes};
use agent_core::log::{LogEvent, LogRecord};
use agent_runtime::history::{HistoryDb, Store};
use agent_runtime::store::Home;
use axum::http::StatusCode;

/// A new home in a temporary directory.
fn home() -> Result<tempfile::TempDir, Box<dyn Error>> {
    Ok(tempfile::tempdir()?)
}

/// Serves the router of the home in `directory`, requests `path` from it and returns the status and the body of the
/// answer.
async fn get_in(directory: &Path, path: &str) -> Result<(StatusCode, String), Box<dyn Error>> {
    let root = AbsolutePath::from_str(directory.to_str().ok_or("temporary path is not UTF-8")?)?;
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

/// A record written at `at` with the event `event` and the message `message`.
fn record(at: &str, event: LogEvent, message: &str) -> Result<LogRecord, Box<dyn Error>> {
    Ok(LogRecord {
        at: at.parse()?,
        module: "agent::daemon".to_owned(),
        event,
        team: None,
        task: None,
        message: message.to_owned(),
        fields: BTreeMap::new(),
        cut: Cut::default(),
    })
}

/// Writes `records` into the history of `directory`, as the daemon writes its log.
fn write_logs(directory: &Path, records: &[LogRecord]) -> Result<(), Box<dyn Error>> {
    let mut db = HistoryDb::open(&directory.join("history.db"), MaxTextBytes::default())?;
    db.write_logs(records)?;
    Ok(())
}

/// The record IDs of a page, in the order of the page.
fn rows(body: &str) -> Vec<&str> {
    body.split("data-log=\"")
        .skip(1)
        .filter_map(|rest| rest.split('"').next())
        .collect()
}

/// Three records, one of each level kind the page colours: info (1), warn (2) and error (3), in that write order.
fn three_levels() -> Result<Vec<LogRecord>, Box<dyn Error>> {
    Ok(vec![
        record("2026-12-01T10:00:00Z", LogEvent::RunStarted, "the run began")?,
        record(
            "2026-12-01T10:00:01Z",
            LogEvent::RunHung,
            "the watchdog stopped a silent run",
        )?,
        record(
            "2026-12-01T10:00:02Z",
            LogEvent::StateSaveFailed,
            "the state could not be saved",
        )?,
    ])
}

#[tokio::test]
async fn page_lists_the_newest_record_first() -> Result<(), Box<dyn Error>> {
    let directory = home()?;
    write_logs(directory.path(), &three_levels()?)?;

    let (status, body) = get_in(directory.path(), "/demon-logs").await?;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(rows(&body), vec!["3", "2", "1"]);
    Ok(())
}

#[tokio::test]
async fn level_filter_shows_the_level_and_up() -> Result<(), Box<dyn Error>> {
    let directory = home()?;
    write_logs(directory.path(), &three_levels()?)?;

    let (_, warn) = get_in(directory.path(), "/demon-logs?level=warn").await?;
    let (_, info) = get_in(directory.path(), "/demon-logs?level=info").await?;

    assert_eq!(rows(&warn), vec!["3", "2"]);
    assert_eq!(rows(&info), vec!["3", "2", "1"]);
    Ok(())
}

#[tokio::test]
async fn text_filter_matches_the_message_ignoring_case() -> Result<(), Box<dyn Error>> {
    let directory = home()?;
    write_logs(directory.path(), &three_levels()?)?;

    let (_, body) = get_in(directory.path(), "/demon-logs?q=WATCHDOG").await?;

    assert_eq!(rows(&body), vec!["2"]);
    Ok(())
}

#[tokio::test]
async fn paging_shows_200_records_a_page() -> Result<(), Box<dyn Error>> {
    let directory = home()?;
    let records = (0..250)
        .map(|second| {
            record(
                "2026-12-01T10:00:00Z",
                LogEvent::RunStarted,
                &format!("record {second}"),
            )
        })
        .collect::<Result<Vec<_>, _>>()?;
    write_logs(directory.path(), &records)?;

    let (_, first) = get_in(directory.path(), "/demon-logs").await?;
    let (_, second) = get_in(directory.path(), "/demon-logs?page=2").await?;

    assert_eq!(rows(&first).len(), 200);
    assert_eq!(rows(&first).first().copied(), Some("250"));
    assert_eq!(rows(&second).len(), 50);
    assert_eq!(rows(&second).last().copied(), Some("1"));
    assert!(first.contains("href=\"/demon-logs?level=all&amp;q=&amp;page=2\""));
    Ok(())
}

#[tokio::test]
async fn fragment_is_the_live_block_of_the_first_page() -> Result<(), Box<dyn Error>> {
    let directory = home()?;
    write_logs(directory.path(), &three_levels()?)?;

    let (status, body) = get_in(directory.path(), "/fragment/daemon-logs?level=all").await?;

    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("id=\"daemon-logs\""));
    assert!(body.contains("hx-trigger=\"sse:tick\""));
    assert!(!body.contains("<html"));
    assert_eq!(rows(&body), vec!["3", "2", "1"]);
    Ok(())
}

#[tokio::test]
async fn a_home_without_history_shows_no_record() -> Result<(), Box<dyn Error>> {
    let directory = home()?;

    let (status, body) = get_in(directory.path(), "/demon-logs").await?;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(rows(&body), Vec::<&str>::new());
    assert!(body.contains("0 records"));
    Ok(())
}

#[tokio::test]
async fn unreadable_history_answers_503() -> Result<(), Box<dyn Error>> {
    let directory = home()?;
    std::fs::write(directory.path().join("history.db"), b"this is not a database")?;

    let (status, _) = get_in(directory.path(), "/demon-logs").await?;

    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    Ok(())
}

#[tokio::test]
async fn a_history_that_is_a_directory_answers_503() -> Result<(), Box<dyn Error>> {
    let directory = home()?;
    std::fs::create_dir(directory.path().join("history.db"))?;

    let (status, _) = get_in(directory.path(), "/demon-logs").await?;

    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    Ok(())
}
