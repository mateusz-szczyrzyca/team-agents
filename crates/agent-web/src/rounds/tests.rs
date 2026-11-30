//! The rounds pages against the fixture state of the teams: four rounds, one of them open.

use std::collections::BTreeMap;
use std::error::Error;
use std::path::Path;

use agent_core::history::{Cut, MaxTextBytes};
use agent_core::ids::{RoundId, TeamId};
use agent_core::local_time::Zone;
use agent_core::log::{LogEvent, LogRecord, LogTeamScope};
use agent_core::state::State;
use agent_core::story::{PromptView, RunFacts, Selection, StepView, StoryOptions, render_with_facts};
use agent_runtime::history::{HistoryDb, Reader, Store};

use super::story::story_of;
use super::{PAGE_SIZE, rounds_page_at};

/// The state of the team pages: an open team with an open round and two closed ones, and a stopped solo team with a
/// closed round.
const FIXTURE: &str = include_str!("../../tests/fixtures/state-teams.json");

const OPEN: &str = "round-20261111-193900-p7w3";
const LATEST_CLOSED: &str = "round-20261111-200000-q9z1";
const MIDDLE_CLOSED: &str = "round-20261111-194500-c3d5";
const OLDEST_CLOSED: &str = "round-20261111-193005-m4k2";

/// The fixture state, read as the daemon wrote it.
fn fixture() -> State {
    State::from_json(FIXTURE).expect("fixture is a valid state")
}

/// The IDs of the rounds on a page, in the order of the page.
fn listed(body: &str) -> Vec<&str> {
    body.split("data-round=\"")
        .skip(1)
        .filter_map(|rest| rest.split('"').next())
        .collect()
}

/// The table row of `round` on a page; empty when the page has no such row, which the assertions then report.
fn row_of<'a>(body: &'a str, round: &str) -> &'a str {
    let marker = format!("data-round=\"{round}\"");
    body.split("<tr").find(|row| row.contains(&marker)).unwrap_or("")
}

#[test]
fn open_rounds_come_first_and_closed_rounds_follow_newest_first() {
    let body = rounds_page_at(&fixture(), Zone::Utc, None, 1, PAGE_SIZE);

    assert_eq!(listed(&body), vec![OPEN, LATEST_CLOSED, MIDDLE_CLOSED, OLDEST_CLOSED]);
}

#[test]
fn a_page_holds_only_its_rounds_and_links_the_next_one() {
    let state = fixture();

    let first = rounds_page_at(&state, Zone::Utc, None, 1, 3);
    assert_eq!(listed(&first), vec![OPEN, LATEST_CLOSED, MIDDLE_CLOSED]);
    assert!(first.contains("href=\"/rounds?page=2\""));

    let second = rounds_page_at(&state, Zone::Utc, None, 2, 3);
    assert_eq!(listed(&second), vec![OLDEST_CLOSED]);
    assert!(!second.contains("href=\"/rounds?page=3\""));
}

#[test]
fn a_row_links_its_round_and_its_team_and_shows_its_item_and_outcome() {
    let body = rounds_page_at(&fixture(), Zone::Utc, None, 1, PAGE_SIZE);

    let open = row_of(&body, OPEN);
    assert!(open.contains("href=\"/round/round-20261111-193900-p7w3\""));
    assert!(open.contains("href=\"/team/team-20261111-193000-a1b2\""));
    assert!(open.contains("1.3"));
    assert!(open.contains("open"));

    let closed = row_of(&body, MIDDLE_CLOSED);
    assert!(closed.contains("approved"));
}

/// Writes two log records of `round` of `team` into the history in `directory`, as the daemon writes them.
fn write_history(directory: &Path, team: &TeamId, round: &RoundId) -> Result<(), Box<dyn Error>> {
    let mut db = HistoryDb::open(&directory.join("history.db"), MaxTextBytes::default())?;
    for message in ["first", "second"] {
        db.write_logs(&[LogRecord {
            at: "2026-11-11T19:38:20Z".parse()?,
            module: "example".to_owned(),
            event: LogEvent::TeamChanged,
            team: Some(LogTeamScope::new(team.clone(), [round.clone()])),
            task: None,
            message: message.to_owned(),
            fields: BTreeMap::new(),
            cut: Cut::default(),
        }])?;
    }
    Ok(())
}

#[test]
fn the_story_of_a_round_is_the_text_the_renderer_gives_for_its_history() -> Result<(), Box<dyn Error>> {
    let directory = tempfile::tempdir()?;
    let team: TeamId = "team-20261111-193000-a1b2".parse()?;
    let round: RoundId = "round-20261111-193900-p7w3".parse()?;
    write_history(directory.path(), &team, &round)?;
    let history = directory.path().join("history.db");

    let story = story_of(&history, &round, Zone::Utc)?;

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
    assert!(story.contains("first"));
    assert_eq!(story, expected);
    Ok(())
}
