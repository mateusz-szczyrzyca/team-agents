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

/// The line of a message that the bus bound to a team by `to: team:<id>` alone: it leaves the `team` field out.
fn team_addressed_message(id: u64, team: &str, text: &str) -> String {
    format!(
        "{{\"id\":{id},\"ts\":\"2026-11-20 10:00:00\",\"from\":\"agentbus\",\"to\":\"team:{team}\",\"kind\":\"team_created\",\"text\":\"{text}\"}}"
    )
}

/// The line of a log record with no team.
fn unteamed_record(event: &str) -> String {
    format!("{{\"ts\":\"2026-11-20T10:00:00Z\",\"level\":\"info\",\"event\":\"{event}\",\"component\":\"agentbus\"}}")
}

#[tokio::test]
async fn a_message_addressed_to_a_team_without_a_team_field_belongs_to_that_team() -> Result<(), Box<dyn Error>> {
    let messages = [team_addressed_message(1, OPEN, "addressed to the open team")];
    let directory = home_with(&messages, &[])?;

    let (_, all) = get_in(directory.path(), "/bus-logs").await?;
    let (_, filtered) = get_in(directory.path(), &format!("/bus-logs?team={OPEN}")).await?;
    let (_, other) = get_in(directory.path(), &format!("/bus-logs?team={OTHER_OPEN}")).await?;

    assert!(all.contains(&format!("data-team=\"{OPEN}\"")));
    assert!(filtered.contains("addressed to the open team"));
    assert!(!other.contains("addressed to the open team"));
    Ok(())
}

#[tokio::test]
async fn a_line_that_cannot_be_decoded_is_an_error_line_and_the_rest_is_shown() -> Result<(), Box<dyn Error>> {
    let messages = [message(1, OPEN, "readable message"), "this is not json".to_owned()];
    let log = [log_record("log_readable", OPEN), "{\"ts\":\"yesterday\"}".to_owned()];
    let directory = home_with(&messages, &log)?;

    let (status, body) = get_in(directory.path(), "/bus-logs").await?;

    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("id=\"bus-error\""));
    assert!(body.contains("1 line(s) of the bus messages cannot be decoded"));
    assert!(body.contains("1 line(s) of the agentbus log cannot be decoded"));
    assert!(body.contains("readable message"));
    assert!(body.contains("log_readable"));
    Ok(())
}

#[tokio::test]
async fn missing_files_are_empty_logs_without_an_error_line() -> Result<(), Box<dyn Error>> {
    let directory = home_with(&[], &[])?;
    std::fs::remove_file(directory.path().join("bus").join("messages.jsonl"))?;
    std::fs::remove_file(directory.path().join("logs").join("agentbus.jsonl"))?;

    let (status, body) = get_in(directory.path(), "/bus-logs").await?;

    assert_eq!(status, StatusCode::OK);
    assert!(!body.contains("id=\"bus-error\""));
    Ok(())
}

#[tokio::test]
async fn a_record_of_no_team_is_shown_only_without_a_filter() -> Result<(), Box<dyn Error>> {
    let log = [unteamed_record("log_of_no_team"), log_record("log_of_a_team", OPEN)];
    let directory = home_with(&[], &log)?;

    let (_, all) = get_in(directory.path(), "/bus-logs").await?;
    let (_, filtered) = get_in(directory.path(), &format!("/bus-logs?team={OPEN}")).await?;

    assert!(all.contains("log_of_no_team"));
    assert!(filtered.contains("log_of_a_team"));
    assert!(!filtered.contains("log_of_no_team"));
    Ok(())
}

#[tokio::test]
async fn the_records_of_a_closed_team_are_not_listed() -> Result<(), Box<dyn Error>> {
    let log = [log_record("log_of_open", OPEN), log_record("log_of_closed", CLOSED)];
    let directory = home_with(&[], &log)?;

    let (_, body) = get_in(directory.path(), "/bus-logs").await?;

    assert!(body.contains("log_of_open"));
    assert!(!body.contains("log_of_closed"));
    Ok(())
}

#[tokio::test]
async fn the_log_records_are_paged_too() -> Result<(), Box<dyn Error>> {
    let log: Vec<String> = (1..=250)
        .map(|number| log_record(&format!("log_number_{number:03}"), OPEN))
        .collect();
    let directory = home_with(&[], &log)?;

    let (_, first) = get_in(directory.path(), "/bus-logs").await?;
    let (_, second) = get_in(directory.path(), "/bus-logs?page=2").await?;

    assert_eq!(first.matches("class=\"bus-record\"").count(), 200);
    assert!(first.contains("log_number_250"));
    assert!(!first.contains("log_number_050"));
    assert_eq!(second.matches("class=\"bus-record\"").count(), 50);
    assert!(second.contains("log_number_050"));
    Ok(())
}

#[tokio::test]
async fn the_older_link_appears_when_only_the_records_overflow_and_keeps_the_filter() -> Result<(), Box<dyn Error>> {
    let log: Vec<String> = (1..=201)
        .map(|number| log_record(&format!("log_{number}"), OPEN))
        .collect();
    let directory = home_with(&[message(1, OPEN, "one message")], &log)?;

    let (_, first) = get_in(directory.path(), &format!("/bus-logs?team={OPEN}")).await?;
    let (_, second) = get_in(directory.path(), &format!("/bus-logs?team={OPEN}&page=2")).await?;

    assert!(first.contains(&format!("href=\"/bus-logs?page=2&amp;team={OPEN}\"")));
    assert!(!first.contains("Newer"));
    assert!(second.contains(&format!("href=\"/bus-logs?page=1&amp;team={OPEN}\"")));
    assert!(!second.contains("Older"));
    Ok(())
}

#[tokio::test]
async fn the_team_and_the_members_are_links_and_other_names_are_text() -> Result<(), Box<dyn Error>> {
    let line = format!(
        "{{\"id\":1,\"ts\":\"2026-11-20 10:00:00\",\"from\":\"codex-1\",\"to\":\"somebody-else\",\"team\":\"{OPEN}\",\"kind\":\"chat\",\"text\":\"hello\"}}"
    );
    let directory = home_with(&[line], &[log_record("log_linked", OPEN)])?;

    let (_, body) = get_in(directory.path(), "/bus-logs").await?;

    assert!(body.contains("href=\"/model/codex-1\""));
    assert!(!body.contains("href=\"/model/somebody-else\""));
    assert_eq!(body.matches(&format!("href=\"/team/{OPEN}\"")).count(), 2);
    Ok(())
}

#[tokio::test]
async fn the_times_are_shown_in_the_machine_zone_not_as_stored() -> Result<(), Box<dyn Error>> {
    let directory = home_with(&[message(1, OPEN, "timed")], &[log_record("log_timed", OPEN)])?;

    let (_, body) = get_in(directory.path(), "/bus-logs").await?;

    // The message time is stored in the machine's zone, so it is shown as it is; the record's UTC form never is.
    assert!(body.contains("2026-11-20 10:00:00"));
    assert!(!body.contains("2026-11-20T10:00:00Z"));
    Ok(())
}

#[tokio::test]
async fn only_the_end_of_a_very_large_log_is_read() -> Result<(), Box<dyn Error>> {
    let padding = "x".repeat(100_000);
    let mut messages = vec![message(1, OPEN, "the oldest message")];
    messages.extend((2..=100).map(|id| message(id, OPEN, &padding)));
    messages.push(message(101, OPEN, "the newest message"));
    let directory = home_with(&messages, &[])?;

    let (status, body) = get_in(directory.path(), "/bus-logs").await?;

    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("the newest message"));
    assert!(!body.contains("the oldest message"));
    assert!(!body.contains("id=\"bus-error\""));
    Ok(())
}

#[tokio::test]
async fn the_filter_and_the_closed_team_are_visible_in_the_data_team_attributes() -> Result<(), Box<dyn Error>> {
    let messages = [
        message(1, OPEN, "m open"),
        message(2, OTHER_OPEN, "m other"),
        message(3, CLOSED, "m closed"),
    ];
    let directory = home_with(&messages, &[])?;

    let (_, all) = get_in(directory.path(), "/bus-logs").await?;
    let (_, filtered) = get_in(directory.path(), &format!("/bus-logs?team={OTHER_OPEN}")).await?;

    assert!(all.contains(&format!("data-team=\"{OPEN}\"")));
    assert!(all.contains(&format!("data-team=\"{OTHER_OPEN}\"")));
    assert!(!all.contains(&format!("data-team=\"{CLOSED}\"")));
    assert!(filtered.contains(&format!("data-team=\"{OTHER_OPEN}\"")));
    assert!(!filtered.contains(&format!("data-team=\"{OPEN}\"")));
    assert!(filtered.contains("data-id=\"2\""));
    assert!(!filtered.contains("data-id=\"1\""));
    Ok(())
}
