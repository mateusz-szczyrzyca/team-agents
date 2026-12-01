//! The rounds pages through the router of a home: the list, its order and page, and one round with its story.

use std::collections::BTreeMap;
use std::error::Error;
use std::path::Path;
use std::str::FromStr;

use agent_core::config::AbsolutePath;
use agent_core::history::{MaxTextBytes, Record, RoundOpening, RoundSubject};
use agent_core::ids::{RoundId, TeamId};
use agent_core::local_time::Zone;
use agent_core::story::{PromptView, RunFacts, Selection, StepView, StoryOptions, render_with_facts};
use agent_runtime::history::{HistoryDb, Reader, Store};
use agent_runtime::store::Home;
use axum::http::StatusCode;

/// The state of the team pages: four rounds, one of them open.
const FIXTURE: &str = include_str!("fixtures/state-teams.json");

const OPEN: &str = "round-20261111-193900-p7w3";
const LATEST_CLOSED: &str = "round-20261111-200000-q9z1";
const MIDDLE_CLOSED: &str = "round-20261111-194500-c3d5";
const OLDEST_CLOSED: &str = "round-20261111-193005-m4k2";
const OPEN_TEAM: &str = "team-20261111-193000-a1b2";

/// A new home in a temporary directory, with a state file when `state` is given.
fn home_with(state: Option<&str>) -> Result<tempfile::TempDir, Box<dyn Error>> {
    let directory = tempfile::tempdir()?;
    if let Some(state) = state {
        std::fs::write(directory.path().join("state.json"), state)?;
    }
    Ok(directory)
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

/// The IDs of the rounds of a list page, in the order of the page.
fn rows(body: &str) -> Vec<&str> {
    body.split("data-round=\"")
        .skip(1)
        .filter_map(|rest| rest.split('"').next())
        .collect()
}

/// Writes the opening of `round` of `team` into the history in `directory`, as the daemon writes it.
fn write_history(directory: &Path, team: &TeamId, round: &str) -> Result<(), Box<dyn Error>> {
    let mut db = HistoryDb::open(&directory.join("history.db"), MaxTextBytes::default())?;
    db.write(&[Record::Round(Box::new(RoundOpening {
        round: RoundId::from_str(round)?,
        team: team.clone(),
        at: "2026-11-11T19:38:20Z".parse()?,
        subject: RoundSubject::Brief("the whole work of the team".to_owned()),
    }))])?;
    Ok(())
}

#[tokio::test]
async fn the_list_shows_the_open_round_first_and_the_closed_ones_newest_first() -> Result<(), Box<dyn Error>> {
    let home = home_with(Some(FIXTURE))?;

    let (status, body) = get_in(home.path(), "/rounds").await?;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(rows(&body), vec![OPEN, LATEST_CLOSED, MIDDLE_CLOSED, OLDEST_CLOSED]);
    Ok(())
}

#[tokio::test]
async fn a_page_number_that_is_not_a_number_shows_the_first_page() -> Result<(), Box<dyn Error>> {
    let home = home_with(Some(FIXTURE))?;

    let (status, body) = get_in(home.path(), "/rounds?page=two").await?;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(rows(&body), vec![OPEN, LATEST_CLOSED, MIDDLE_CLOSED, OLDEST_CLOSED]);
    Ok(())
}

#[tokio::test]
async fn a_home_without_state_lists_no_rounds() -> Result<(), Box<dyn Error>> {
    let home = home_with(None)?;

    let (status, body) = get_in(home.path(), "/rounds").await?;

    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("No rounds yet."));
    assert_eq!(rows(&body), Vec::<&str>::new());
    Ok(())
}

#[tokio::test]
async fn the_round_page_shows_its_story_as_the_renderer_gives_it_for_the_history() -> Result<(), Box<dyn Error>> {
    let home = home_with(Some(FIXTURE))?;
    let team = TeamId::from_str(OPEN_TEAM)?;
    write_history(home.path(), &team, OPEN)?;
    let history = home.path().join("history.db");
    let round = RoundId::from_str(OPEN)?;
    let reader = Reader::open(&history)?;
    let records = reader.round_records(&round)?;
    let options = StoryOptions {
        prompts: PromptView::Preview,
        steps: StepView::Listed,
    };
    let facts = RunFacts {
        usage: BTreeMap::new(),
        exits: BTreeMap::new(),
    };
    let expected = render_with_facts(&records, &Selection::Round(round), options, Zone::Utc, &facts);

    let (status, body) = get_in(home.path(), &format!("/round/{OPEN}")).await?;

    assert_eq!(status, StatusCode::OK);
    assert!(body.contains(&format!("<pre id=\"story\">{expected}</pre>")));
    assert!(body.contains(&format!("href=\"/team/{OPEN_TEAM}\"")));
    Ok(())
}

#[tokio::test]
async fn an_unknown_round_has_no_page() -> Result<(), Box<dyn Error>> {
    let home = home_with(Some(FIXTURE))?;

    let (status, _) = get_in(home.path(), "/round/round-20261111-000000-zzzz").await?;

    assert_eq!(status, StatusCode::NOT_FOUND);
    Ok(())
}

#[tokio::test]
async fn a_round_without_a_history_file_has_an_empty_story() -> Result<(), Box<dyn Error>> {
    let home = home_with(Some(FIXTURE))?;

    let (status, body) = get_in(home.path(), &format!("/round/{OPEN}")).await?;

    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("<pre id=\"story\"></pre>"));
    Ok(())
}

#[tokio::test]
async fn an_unreadable_history_is_a_503_page_that_names_no_path() -> Result<(), Box<dyn Error>> {
    let home = home_with(Some(FIXTURE))?;
    std::fs::write(home.path().join("history.db"), "not a SQLite database")?;

    let (status, body) = get_in(home.path(), &format!("/round/{OPEN}")).await?;

    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(body.contains("The data of the harness cannot be read"));
    assert!(!body.contains(&home.path().display().to_string()));
    Ok(())
}

/// The labels the stacked cards of a phone show, which the header of the table gives on a wide screen.
const ROUND_LABELS: [&str; 8] = ["Round", "Item", "Team", "Holder", "Start", "Duration", "PR", "Outcome"];

#[tokio::test]
async fn every_cell_of_the_rounds_list_carries_the_label_of_its_column() -> Result<(), Box<dyn Error>> {
    let home = home_with(Some(FIXTURE))?;

    let (status, body) = get_in(home.path(), "/rounds").await?;

    assert_eq!(status, StatusCode::OK);
    let rows: Vec<&str> = body.split("<tr data-round=\"").skip(1).collect();
    assert_eq!(rows.len(), 4);
    for row in rows {
        let row = row.split("</tr>").next().ok_or("a row without its end")?;
        let labels: Vec<&str> = row
            .split("<td")
            .skip(1)
            .map(|cell| {
                cell.strip_prefix(" data-label=\"")
                    .and_then(|rest| rest.split('"').next())
                    .unwrap_or("")
            })
            .collect();
        assert_eq!(labels, ROUND_LABELS);
    }
    Ok(())
}
