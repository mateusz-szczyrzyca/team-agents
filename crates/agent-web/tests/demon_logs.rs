//! The daemon logs page and its fragment through the router of a home: order, filters, paging and the live trigger.

use std::collections::BTreeMap;
use std::error::Error;
use std::path::Path;
use std::str::FromStr;

use agent_core::config::AbsolutePath;
use agent_core::history::{Cut, MaxTextBytes};
use agent_core::log::{LogEvent, LogRecord, LogTaskScope, LogTeamScope};
use agent_runtime::history::{HistoryDb, Store};
use agent_runtime::store::Home;
use axum::http::StatusCode;

/// The team of the rows that have one.
const TEAM: &str = "team-20261111-193000-a1b2";
/// The task of the rows that have one.
const TASK: &str = "task-20261111-193100-c3d4";

/// A row of the daemon log to write.
fn record(event: LogEvent, message: &str) -> Result<LogRecord, Box<dyn Error>> {
    Ok(LogRecord {
        at: "2026-11-11T19:38:20Z".parse()?,
        module: "agent::daemon".to_owned(),
        event,
        team: None,
        task: None,
        message: message.to_owned(),
        fields: BTreeMap::new(),
        cut: Cut::default(),
    })
}

/// Writes `records` into the history of the home in `directory`, one by one so that their IDs count up from 1.
fn write_logs(directory: &Path, records: &[LogRecord]) -> Result<(), Box<dyn Error>> {
    let mut db = HistoryDb::open(&directory.join("history.db"), MaxTextBytes::default())?;
    for record in records {
        db.write_logs(std::slice::from_ref(record))?;
    }
    Ok(())
}

/// Serves the router of the home in `directory`, requests `path` from it and returns the status and the body.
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

/// The IDs of the rows of a page, in the order of the page.
fn ids(body: &str) -> Vec<i64> {
    body.split("<tr data-id=\"")
        .skip(1)
        .filter_map(|rest| rest.split('"').next())
        .filter_map(|id| id.parse().ok())
        .collect()
}

/// A home with `records` in its history.
fn home_with(records: &[LogRecord]) -> Result<tempfile::TempDir, Box<dyn Error>> {
    let directory = tempfile::tempdir()?;
    write_logs(directory.path(), records)?;
    Ok(directory)
}

#[tokio::test]
async fn the_rows_come_newest_first() -> Result<(), Box<dyn Error>> {
    let home = home_with(&[
        record(LogEvent::RunStarted, "first")?,
        record(LogEvent::RunStarted, "second")?,
        record(LogEvent::RunStarted, "third")?,
    ])?;

    let (status, body) = get_in(home.path(), "/demon-logs").await?;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(ids(&body), vec![3, 2, 1]);
    Ok(())
}

#[tokio::test]
async fn a_row_carries_its_level_and_its_message() -> Result<(), Box<dyn Error>> {
    let home = home_with(&[record(LogEvent::BusDown, "the bus is down <now>")?])?;

    let (_, body) = get_in(home.path(), "/demon-logs").await?;

    assert!(body.contains("<tr data-id=\"1\" data-level=\"warn\">"), "{body}");
    assert!(body.contains("the bus is down &lt;now&gt;"), "{body}");
    Ok(())
}

#[tokio::test]
async fn the_level_warn_hides_an_info_row_and_the_default_hides_a_debug_row() -> Result<(), Box<dyn Error>> {
    let home = home_with(&[
        record(LogEvent::DecisionTaken, "debug row")?,
        record(LogEvent::RunStarted, "info row")?,
        record(LogEvent::BusDown, "warn row")?,
    ])?;

    let (_, warn) = get_in(home.path(), "/demon-logs?level=warn").await?;
    let (_, default) = get_in(home.path(), "/demon-logs").await?;
    let (_, info) = get_in(home.path(), "/demon-logs?level=info").await?;
    let (_, all) = get_in(home.path(), "/demon-logs?level=all").await?;

    assert_eq!(ids(&warn), vec![3]);
    assert_eq!(ids(&default), vec![3, 2]);
    assert_eq!(ids(&info), vec![3, 2]);
    assert_eq!(ids(&all), vec![3, 2, 1]);
    Ok(())
}

#[tokio::test]
async fn an_unknown_level_is_the_default_one() -> Result<(), Box<dyn Error>> {
    let home = home_with(&[
        record(LogEvent::DecisionTaken, "debug row")?,
        record(LogEvent::RunStarted, "info row")?,
    ])?;

    let (status, body) = get_in(home.path(), "/demon-logs?level=loud").await?;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(ids(&body), vec![2]);
    Ok(())
}

#[tokio::test]
async fn the_text_filters_the_rows_and_a_percent_sign_matches_only_itself() -> Result<(), Box<dyn Error>> {
    let home = home_with(&[
        record(LogEvent::RunStarted, "100% done")?,
        record(LogEvent::RunStarted, "100 done")?,
        record(LogEvent::RunStarted, "Other Row")?,
    ])?;

    let (_, percent) = get_in(home.path(), "/demon-logs?q=100%25").await?;
    let (_, other) = get_in(home.path(), "/demon-logs?q=other+row").await?;
    let (_, none) = get_in(home.path(), "/demon-logs?q=missing").await?;

    assert_eq!(ids(&percent), vec![1]);
    assert_eq!(ids(&other), vec![3]);
    assert_eq!(ids(&none), Vec::<i64>::new());
    Ok(())
}

#[tokio::test]
async fn the_filter_form_keeps_what_was_asked_for() -> Result<(), Box<dyn Error>> {
    let home = home_with(&[record(LogEvent::BusDown, "row")?])?;

    let (_, body) = get_in(home.path(), "/demon-logs?level=warn&q=a%22%3Cb").await?;

    assert!(body.contains("id=\"log-filter\""), "{body}");
    assert!(body.contains("<select name=\"level\">"), "{body}");
    assert!(body.contains("<option value=\"warn\" selected>"), "{body}");
    assert!(body.contains("<input name=\"q\""), "{body}");
    assert!(body.contains("value=\"a&quot;&lt;b\""), "{body}");
    Ok(())
}

#[tokio::test]
async fn a_row_links_its_team_and_its_task_and_shows_how_often_it_was_recorded() -> Result<(), Box<dyn Error>> {
    let mut scoped = record(LogEvent::BusDown, "again")?;
    scoped.team = Some(LogTeamScope::new(TEAM.parse()?, Vec::new()));
    scoped.task = Some(LogTaskScope::new(TASK.parse()?, None));
    let home = home_with(&[scoped.clone(), scoped, record(LogEvent::RunStarted, "once")?])?;

    let (_, body) = get_in(home.path(), "/demon-logs").await?;

    assert!(body.contains(&format!("<a href=\"/team/{TEAM}\">")), "{body}");
    assert!(body.contains(&format!("<a href=\"/task/{TASK}\">")), "{body}");
    assert_eq!(body.matches("×2").count(), 1, "{body}");
    assert_eq!(ids(&body), vec![2, 1], "the repeated warning is one row: {body}");
    Ok(())
}

#[tokio::test]
async fn a_full_page_shows_200_rows_and_an_older_link_to_the_page_that_holds_the_rest() -> Result<(), Box<dyn Error>> {
    let records = (1..=201)
        .map(|n| record(LogEvent::RunStarted, &format!("row {n}")))
        .collect::<Result<Vec<_>, _>>()?;
    let home = home_with(&records)?;

    let (_, first) = get_in(home.path(), "/demon-logs?level=info&q=row").await?;
    let shown = ids(&first);
    let (_, second) = get_in(home.path(), "/demon-logs?level=info&q=row&before=2").await?;

    assert_eq!(shown.len(), 200);
    assert_eq!(shown.first(), Some(&201));
    assert_eq!(shown.last(), Some(&2));
    assert!(
        first.contains("href=\"/demon-logs?level=info&amp;q=row&amp;before=2\">Older</a>"),
        "{first}"
    );
    assert_eq!(ids(&second), vec![1]);
    assert!(!second.contains(">Older</a>"), "{second}");
    Ok(())
}

#[tokio::test]
async fn a_short_page_has_no_older_link() -> Result<(), Box<dyn Error>> {
    let home = home_with(&[record(LogEvent::RunStarted, "only")?])?;

    let (_, body) = get_in(home.path(), "/demon-logs").await?;

    assert!(!body.contains(">Older</a>"), "{body}");
    Ok(())
}

#[tokio::test]
async fn the_newest_page_reloads_on_every_tick_and_a_page_of_older_rows_does_not() -> Result<(), Box<dyn Error>> {
    let home = home_with(&[record(LogEvent::RunStarted, "a")?, record(LogEvent::RunStarted, "b")?])?;

    let (_, newest) = get_in(home.path(), "/demon-logs?level=warn&q=a%26b").await?;
    let (_, older) = get_in(home.path(), "/demon-logs?before=2").await?;

    assert!(newest.contains("hx-trigger=\"sse:tick\""), "{newest}");
    assert!(
        newest.contains("hx-get=\"/fragment/demon-logs?level=warn&amp;q=a%26b\""),
        "{newest}"
    );
    assert!(!older.contains("sse:tick"), "{older}");
    Ok(())
}

#[tokio::test]
async fn the_fragment_is_the_table_alone_and_keeps_its_filter() -> Result<(), Box<dyn Error>> {
    let home = home_with(&[
        record(LogEvent::DecisionTaken, "quiet")?,
        record(LogEvent::BusDown, "loud")?,
    ])?;

    let (status, body) = get_in(home.path(), "/fragment/demon-logs?level=warn").await?;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(ids(&body), vec![2]);
    assert!(body.contains("hx-trigger=\"sse:tick\""), "{body}");
    assert!(!body.contains("<nav"), "{body}");
    Ok(())
}

#[tokio::test]
async fn a_home_without_history_shows_no_rows() -> Result<(), Box<dyn Error>> {
    let home = tempfile::tempdir()?;

    let (status, body) = get_in(home.path(), "/demon-logs").await?;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(ids(&body), Vec::<i64>::new());
    assert!(body.contains("No log records."), "{body}");
    Ok(())
}

#[tokio::test]
async fn an_unreadable_history_gives_one_line_and_503_in_the_layout() -> Result<(), Box<dyn Error>> {
    let home = tempfile::tempdir()?;
    std::fs::write(
        home.path().join("history.db"),
        b"this is not a database at all, not even close",
    )?;

    let (page, body) = get_in(home.path(), "/demon-logs").await?;
    let (fragment, _) = get_in(home.path(), "/fragment/demon-logs").await?;

    assert_eq!(page, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(fragment, StatusCode::SERVICE_UNAVAILABLE);
    assert!(body.contains("history unavailable: "), "{body}");
    assert!(body.contains("id=\"menu\""), "{body}");
    assert!(
        !body.contains(home.path().to_str().ok_or("path")?),
        "the page names no path: {body}"
    );
    Ok(())
}
