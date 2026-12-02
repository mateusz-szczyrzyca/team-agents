//! The daemon logs page `/demon-logs` and its fragment: the rows of the daemon log, newest first, filtered by level and
//! text, paged by a cursor of 200 rows, refreshed by ticks only while it shows the newest page.

use std::collections::BTreeMap;
use std::error::Error;
use std::str::FromStr;
use std::sync::Arc;

use agent_core::config::AbsolutePath;
use agent_core::history::{Cut, MaxTextBytes};
use agent_core::ids::{TaskId, TeamId};
use agent_core::log::{LogEvent, LogRecord, LogTaskScope, LogTeamScope};
use agent_core::state::Timestamp;
use agent_runtime::history::{DEFAULT_QUEUE, History, HistoryDb, Problem, Reporter, Setup};
use agent_runtime::store::Home;
use agent_web::server::router_with_home;
use reqwest::StatusCode;

/// The team of the rows that carry one.
const TEAM: &str = "team-20261115-090000-log1";

/// The task of the rows that carry one.
const TASK: &str = "task-20261115-090000-cld1";

/// Ignores what the writer reports: the fixtures are written once and nothing else is asked of the writer.
#[derive(Debug)]
struct Silent;

impl Reporter for Silent {
    fn report(&self, _problem: &Problem) {}
}

/// A history with `records` written in order, in a home of its own.
fn home_with(records: Vec<LogRecord>) -> Result<(tempfile::TempDir, Home), Box<dyn Error>> {
    let directory = tempfile::tempdir()?;
    let home = Home::new(
        &directory
            .path()
            .to_str()
            .ok_or("non-UTF-8 temp path")?
            .parse::<AbsolutePath>()?,
    );
    let db = HistoryDb::open(&home.history_file(), MaxTextBytes::default())?;
    let started = History::start(
        db,
        Setup {
            reporter: Arc::new(Silent),
            capacity: DEFAULT_QUEUE,
        },
    )?;
    for record in records {
        started.history.record_log(record);
    }
    started.writer.close()?;
    Ok((directory, home))
}

/// One row of the log: `event` at the moment `number` seconds after the start, with `message`, and the team and task
/// it belongs to when `scoped` is set.
fn row(number: i64, event: LogEvent, message: &str, scoped: bool) -> Result<LogRecord, Box<dyn Error>> {
    let (team, task) = if scoped {
        let team = TeamId::from_str(TEAM)?;
        (
            Some(LogTeamScope::new(team, [])),
            Some(LogTaskScope::new(TaskId::from_str(TASK)?, None)),
        )
    } else {
        (None, None)
    };
    Ok(LogRecord {
        at: Timestamp::from_utc(time::UtcDateTime::from_unix_timestamp(1_763_200_000 + number)?)?,
        module: "agent::daemon".to_owned(),
        event,
        team,
        task,
        message: message.to_owned(),
        fields: BTreeMap::default(),
        cut: Cut::default(),
    })
}

/// The status and the body of a GET of `path` from a server of `home`.
async fn body(home: &Home, path: &str) -> Result<(StatusCode, String), Box<dyn Error>> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let stop = Arc::new(tokio::sync::Notify::new());
    let stopped = Arc::clone(&stop);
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

/// The row IDs of `html` in the order they appear.
fn shown_ids(html: &str) -> Vec<i64> {
    html.match_indices("data-id=\"")
        .filter_map(|(at, marker)| {
            let rest = html.get(at + marker.len()..)?;
            rest.split('"').next()?.parse().ok()
        })
        .collect()
}

#[tokio::test]
async fn rows_come_newest_first_with_links_to_their_team_and_task() -> Result<(), Box<dyn Error>> {
    let (_directory, home) = home_with(vec![
        row(1, LogEvent::RunStarted, "first run", false)?,
        row(2, LogEvent::CliOutputUnreadable, "unreadable output", true)?,
        row(3, LogEvent::RunStarted, "third run", true)?,
    ])?;

    let (status, html) = body(&home, "/demon-logs").await?;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(shown_ids(&html), [3, 2, 1]);
    assert!(html.contains("id=\"log-filter\""));
    assert!(html.contains("name=\"level\""));
    assert!(html.contains("name=\"q\""));
    assert!(html.contains(&format!("href=\"/team/{TEAM}\"")));
    assert!(html.contains(&format!("href=\"/task/{TASK}\"")));
    assert!(html.contains("data-level=\"warn\""));
    Ok(())
}

#[tokio::test]
async fn the_minimum_level_hides_the_rows_below_it() -> Result<(), Box<dyn Error>> {
    let (_directory, home) = home_with(vec![
        row(1, LogEvent::RunStarted, "an info row", false)?,
        row(2, LogEvent::CliOutputUnreadable, "a warn row", false)?,
        row(3, LogEvent::DecisionTaken, "a debug row", false)?,
    ])?;

    let (_, default) = body(&home, "/demon-logs").await?;
    let (_, warn) = body(&home, "/demon-logs?level=warn").await?;
    let (_, all) = body(&home, "/demon-logs?level=all").await?;

    assert_eq!(shown_ids(&default), [2, 1]);
    assert_eq!(shown_ids(&warn), [2]);
    assert_eq!(shown_ids(&all), [3, 2, 1]);
    Ok(())
}

#[tokio::test]
async fn the_text_filter_keeps_the_rows_that_match() -> Result<(), Box<dyn Error>> {
    let (_directory, home) = home_with(vec![
        row(1, LogEvent::RunStarted, "first run", false)?,
        row(2, LogEvent::RunStarted, "second run", false)?,
    ])?;

    let (status, html) = body(&home, "/demon-logs?q=FIRST").await?;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(shown_ids(&html), [1]);
    Ok(())
}

#[tokio::test]
async fn a_full_page_leads_to_the_older_rows_by_a_cursor() -> Result<(), Box<dyn Error>> {
    let records = (1..=201)
        .map(|number| row(number, LogEvent::RunStarted, &format!("run {number}"), false))
        .collect::<Result<Vec<_>, _>>()?;
    let (_directory, home) = home_with(records)?;

    let (_, first) = body(&home, "/demon-logs").await?;
    let (_, older) = body(&home, "/demon-logs?before=2").await?;

    let shown = shown_ids(&first);
    assert_eq!(shown.len(), 200);
    assert_eq!(shown.first(), Some(&201));
    assert_eq!(shown.last(), Some(&2));
    assert!(first.contains(">Older</a>"));
    assert!(first.contains("before=2"));
    assert_eq!(shown_ids(&older), [1]);
    assert!(!older.contains(">Older</a>"));
    Ok(())
}

#[tokio::test]
async fn only_the_newest_page_refreshes_on_ticks() -> Result<(), Box<dyn Error>> {
    let (_directory, home) = home_with(vec![row(1, LogEvent::RunStarted, "a run", false)?])?;

    let (_, page) = body(&home, "/demon-logs").await?;
    let (_, fragment) = body(&home, "/fragment/demon-logs").await?;
    let (_, older) = body(&home, "/demon-logs?before=5").await?;

    assert!(page.contains("hx-trigger=\"sse:tick\""));
    assert!(fragment.contains("hx-trigger=\"sse:tick\""));
    assert_eq!(shown_ids(&fragment), [1]);
    assert!(!older.contains("sse:tick"));
    Ok(())
}

#[tokio::test]
async fn a_home_without_history_shows_an_empty_table() -> Result<(), Box<dyn Error>> {
    let directory = tempfile::tempdir()?;
    let home = Home::new(
        &directory
            .path()
            .to_str()
            .ok_or("non-UTF-8 temp path")?
            .parse::<AbsolutePath>()?,
    );

    let (status, html) = body(&home, "/demon-logs").await?;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(shown_ids(&html), Vec::<i64>::new());
    Ok(())
}

#[tokio::test]
async fn an_unreadable_history_is_503_with_the_reason() -> Result<(), Box<dyn Error>> {
    let directory = tempfile::tempdir()?;
    let home = Home::new(
        &directory
            .path()
            .to_str()
            .ok_or("non-UTF-8 temp path")?
            .parse::<AbsolutePath>()?,
    );
    std::fs::write(home.history_file(), b"this is not a database")?;

    let (status, html) = body(&home, "/demon-logs").await?;
    let (fragment_status, _) = body(&home, "/fragment/demon-logs").await?;

    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(html.contains("history unavailable: "));
    assert!(html.contains("data-page=\"/teams\""));
    assert_eq!(fragment_status, StatusCode::SERVICE_UNAVAILABLE);
    Ok(())
}

#[tokio::test]
async fn an_unknown_level_is_refused() -> Result<(), Box<dyn Error>> {
    let (_directory, home) = home_with(vec![row(1, LogEvent::RunStarted, "a run", false)?])?;

    let (status, _) = body(&home, "/demon-logs?level=loud").await?;

    assert_eq!(status, StatusCode::BAD_REQUEST);
    Ok(())
}

#[tokio::test]
async fn the_text_filter_decodes_its_escapes_and_a_bad_value_is_refused() -> Result<(), Box<dyn Error>> {
    let (_directory, home) = home_with(vec![
        row(1, LogEvent::RunStarted, "100% done", false)?,
        row(2, LogEvent::RunStarted, "100x done", false)?,
    ])?;

    let (status, escaped) = body(&home, "/demon-logs?q=100%25+done").await?;
    let (bad_cursor, _) = body(&home, "/demon-logs?before=abc").await?;
    let (bad_text, _) = body(&home, "/demon-logs?q=%FF").await?;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(shown_ids(&escaped), [1]);
    assert_eq!(bad_cursor, StatusCode::BAD_REQUEST);
    assert_eq!(bad_text, StatusCode::BAD_REQUEST);
    Ok(())
}
