//! The bus logs page `/bus-logs` through the router of a home: the messages of the teams that are not closed, the
//! agentbus log records, their order, the team filter, the paging and an unreadable bus file.

use std::error::Error;
use std::path::Path;
use std::str::FromStr;

use agent_core::config::AbsolutePath;
use agent_runtime::store::Home;
use axum::http::StatusCode;

/// The state of the bus tests: four teams, two open (`OPEN`, `OTHER_OPEN`) and two closed (`CLOSED` and another).
const FIXTURE: &str = include_str!("fixtures/state-bus.json");

/// A team that is not closed in the fixture.
const OPEN: &str = "team-20261120-100000-w001";
/// Another team that is not closed in the fixture.
const OTHER_OPEN: &str = "team-20261120-100300-n004";
/// A team that is closed in the fixture.
const CLOSED: &str = "team-20261120-100100-d002";

/// The line of one bus message as the bus writes it: its ID, its team (bound by `team` and `to`), and its text.
fn message(id: u64, team: &str, text: &str) -> String {
    format!(
        "{{\"id\":{id},\"ts\":\"2026-11-20 10:00:00\",\"from\":\"lead\",\"to\":\"team:{team}\",\"team\":\"{team}\",\"kind\":\"chat\",\"text\":\"{text}\"}}"
    )
}

/// The line of one agentbus log record of `team`, named by `event`.
fn log_record(event: &str, team: &str) -> String {
    format!(
        "{{\"ts\":\"2026-11-20T10:00:00Z\",\"level\":\"info\",\"event\":\"{event}\",\"component\":\"agentbus\",\"team\":\"{team}\"}}"
    )
}

/// A home in a temporary directory with the fixture state, the bus messages `messages` and the log records `log`,
/// one line each.
fn home_with(messages: &[String], log: &[String]) -> Result<tempfile::TempDir, Box<dyn Error>> {
    let directory = tempfile::tempdir()?;
    std::fs::write(directory.path().join("state.json"), FIXTURE)?;
    std::fs::create_dir_all(directory.path().join("bus"))?;
    std::fs::create_dir_all(directory.path().join("logs"))?;
    std::fs::write(directory.path().join("bus").join("messages.jsonl"), lines(messages))?;
    std::fs::write(directory.path().join("logs").join("agentbus.jsonl"), lines(log))?;
    Ok(directory)
}

/// The lines joined with a line break at the end of each.
fn lines(lines: &[String]) -> String {
    lines.iter().fold(String::new(), |mut text, line| {
        text.push_str(line);
        text.push('\n');
        text
    })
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

#[tokio::test]
async fn the_messages_and_the_log_records_are_listed_newest_first() -> Result<(), Box<dyn Error>> {
    let messages = [
        message(1, OPEN, "first message"),
        message(2, OPEN, "second message"),
        message(3, OPEN, "third message"),
    ];
    let log = [log_record("log_one", OPEN), log_record("log_two", OPEN)];
    let directory = home_with(&messages, &log)?;

    let (status, body) = get_in(directory.path(), "/bus-logs").await?;

    assert_eq!(status, StatusCode::OK);
    let third = body
        .find("third message")
        .ok_or("the newest message is not on the page")?;
    let second = body
        .find("second message")
        .ok_or("the second message is not on the page")?;
    let first = body
        .find("first message")
        .ok_or("the oldest message is not on the page")?;
    assert!(third < second && second < first);
    let newer = body.find("log_two").ok_or("the newest log record is not on the page")?;
    let older = body.find("log_one").ok_or("the oldest log record is not on the page")?;
    assert!(newer < older);
    Ok(())
}

#[tokio::test]
async fn a_team_filter_keeps_only_the_messages_and_records_of_that_team() -> Result<(), Box<dyn Error>> {
    let messages = [
        message(1, OPEN, "for the first team"),
        message(2, OTHER_OPEN, "for the other team"),
    ];
    let log = [log_record("log_first", OPEN), log_record("log_other", OTHER_OPEN)];
    let directory = home_with(&messages, &log)?;

    let (status, body) = get_in(directory.path(), &format!("/bus-logs?team={OTHER_OPEN}")).await?;

    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("for the other team"));
    assert!(!body.contains("for the first team"));
    assert!(body.contains("log_other"));
    assert!(!body.contains("log_first"));
    Ok(())
}

#[tokio::test]
async fn the_messages_of_a_closed_team_are_not_listed() -> Result<(), Box<dyn Error>> {
    let messages = [
        message(1, OPEN, "open team text"),
        message(2, CLOSED, "closed team text"),
    ];
    let directory = home_with(&messages, &[])?;

    let (status, body) = get_in(directory.path(), "/bus-logs").await?;

    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("open team text"));
    assert!(!body.contains("closed team text"));
    Ok(())
}

#[tokio::test]
async fn a_page_holds_200_entries_and_the_next_page_the_rest() -> Result<(), Box<dyn Error>> {
    let messages: Vec<String> = (1..=250)
        .map(|id| message(id, OPEN, &format!("message {id}")))
        .collect();
    let directory = home_with(&messages, &[])?;

    let (status, first) = get_in(directory.path(), "/bus-logs").await?;
    let (second_status, second) = get_in(directory.path(), "/bus-logs?page=2").await?;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(second_status, StatusCode::OK);
    assert_eq!(first.matches("class=\"bus-message\"").count(), 200);
    assert!(first.contains("data-id=\"250\""));
    assert!(!first.contains("data-id=\"50\""));
    assert_eq!(second.matches("class=\"bus-message\"").count(), 50);
    assert!(second.contains("data-id=\"50\""));
    assert!(second.contains("data-id=\"1\""));
    Ok(())
}

#[tokio::test]
async fn an_unreadable_bus_file_is_an_error_line_on_a_200_page() -> Result<(), Box<dyn Error>> {
    let directory = home_with(&[], &[log_record("log_still_read", OPEN)])?;
    std::fs::remove_file(directory.path().join("bus").join("messages.jsonl"))?;
    std::fs::create_dir(directory.path().join("bus").join("messages.jsonl"))?;

    let (status, body) = get_in(directory.path(), "/bus-logs").await?;

    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("id=\"bus-error\""));
    assert!(body.contains("log_still_read"));
    Ok(())
}
