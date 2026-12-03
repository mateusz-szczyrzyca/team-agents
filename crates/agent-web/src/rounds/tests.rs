//! The rounds pages against the fixture state of the teams: four rounds, one of them open.

use std::collections::BTreeMap;
use std::error::Error;
use std::path::Path;

use agent_core::history::{MaxTextBytes, Record, RoundOpening, RoundSubject};
use agent_core::ids::{RoundId, TeamId};
use agent_core::local_time::Zone;
use agent_core::state::State;
use agent_core::story::{PromptView, RunFacts, Selection, StepView, StoryOptions, render_with_facts};
use agent_runtime::history::{HistoryDb, Reader, Store};

/// The brief of the round the history holds: the story shows it.
const BRIEF: &str = "the whole work of the team";

use super::story::story_of;
use super::{PAGE_SIZE, rounds_page_at};
use super::{PullLink, pull_request_html};
use crate::html::Html;
use agent_core::round_work::DraftPull;
use agent_core::state::{PrNumber, PullRequest};
use agent_runtime::github::RepoSlug;
use std::num::NonZeroU32;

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

/// Writes the opening of `round` of `team` into the history in `directory`, as the daemon writes it.
fn write_history(directory: &Path, team: &TeamId, round: &RoundId) -> Result<(), Box<dyn Error>> {
    let mut db = HistoryDb::open(&directory.join("history.db"), MaxTextBytes::default())?;
    db.write(&[Record::Round(Box::new(RoundOpening {
        round: round.clone(),
        team: team.clone(),
        at: "2026-11-11T19:38:20Z".parse()?,
        subject: RoundSubject::Brief(BRIEF.to_owned()),
    }))])?;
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
    assert!(story.contains(BRIEF));
    assert_eq!(story, expected);
    Ok(())
}

/// A pull request of the fixture's team, opened at the time the fixture's item 1.2 was.
fn pull_request(number: u32) -> Result<PullRequest, Box<dyn Error>> {
    Ok(PullRequest {
        number: PrNumber::new(NonZeroU32::new(number).ok_or("a pull request number is not zero")?),
        branch: "agents/codex-1/item-1-2".parse()?,
        opened_at: "2026-11-11T19:32:00Z".parse()?,
    })
}

#[test]
fn a_pull_request_links_to_its_repository_and_a_draft_is_marked() -> Result<(), Box<dyn Error>> {
    let pr = pull_request(80)?;
    let repo = RepoSlug::from_remote_url("git@github.com:example/agents.git")?;

    let mut html = Html::new();
    pull_request_html(
        &mut html,
        Some(&pr),
        Some(&PullLink {
            repo: Some(repo.clone()),
            draft: DraftPull::Open,
        }),
    );
    assert_eq!(
        html.finish(),
        "<span><a href=\"https://github.com/example/agents/pull/80\">PR #80</a> (draft)</span>"
    );

    let mut html = Html::new();
    pull_request_html(
        &mut html,
        Some(&pr),
        Some(&PullLink {
            repo: Some(repo),
            draft: DraftPull::Absent,
        }),
    );
    assert_eq!(
        html.finish(),
        "<span><a href=\"https://github.com/example/agents/pull/80\">PR #80</a></span>"
    );

    let mut html = Html::new();
    pull_request_html(
        &mut html,
        Some(&pr),
        Some(&PullLink {
            repo: None,
            draft: DraftPull::Open,
        }),
    );
    assert_eq!(html.finish(), "<span>PR #80 (draft)</span>");

    let mut html = Html::new();
    pull_request_html(&mut html, None, None);
    assert_eq!(html.finish(), "local only");
    Ok(())
}

#[test]
fn a_pull_request_and_its_draft_mark_are_one_wrapped_value() -> Result<(), Box<dyn Error>> {
    let pr = pull_request(80)?;
    let repo = RepoSlug::from_remote_url("git@github.com:example/agents.git")?;

    let mut html = Html::new();
    pull_request_html(
        &mut html,
        Some(&pr),
        Some(&PullLink {
            repo: Some(repo),
            draft: DraftPull::Open,
        }),
    );
    assert_eq!(
        html.finish(),
        "<span><a href=\"https://github.com/example/agents/pull/80\">PR #80</a> (draft)</span>"
    );

    let mut html = Html::new();
    pull_request_html(
        &mut html,
        Some(&pr),
        Some(&PullLink {
            repo: None,
            draft: DraftPull::Open,
        }),
    );
    assert_eq!(html.finish(), "<span>PR #80 (draft)</span>");
    Ok(())
}

/// Renders the list and detail outcome of a fixture round with controlled delivery evidence.
fn rendered_outcomes(
    outcome: &str,
    has_pr: bool,
    repository: Option<&str>,
) -> Result<(String, String), Box<dyn Error>> {
    let mut value: serde_json::Value = serde_json::from_str(&fixture().to_json()?)?;
    let round = &mut value["teams"][0]["rounds"][0];
    round["state"] = if outcome == "open" {
        serde_json::json!({"status": "open"})
    } else {
        serde_json::json!({"status": "closed", "at": "2026-11-11T19:38:00Z", "how": outcome})
    };
    if has_pr {
        round["delivery"] = serde_json::to_value(pull_request(80)?)?;
        // A delivery claim must name a PR owned by a different round of the team.
        value["teams"][0]["task_list"] = serde_json::json!(
            value["teams"][0]["task_list"]
                .as_str()
                .ok_or("task list missing")?
                .replace("[x] 1.1", "[ ] 1.1")
        );
        let mut owner = value["teams"][0]["rounds"][0].clone();
        owner["id"] = serde_json::json!("round-20261111-193001-a1b2");
        owner["item"] = serde_json::json!("1.1");
        owner.as_object_mut().ok_or("round object missing")?.remove("delivery");
        value["teams"][0]["items"][0]["phase"] = value["teams"][0]["items"][1]["phase"].clone();
        value["teams"][0]["rounds"]
            .as_array_mut()
            .ok_or("rounds missing")?
            .push(owner);
    }
    let state = State::from_json(&serde_json::to_string(&value)?)?;
    let id: RoundId = OLDEST_CLOSED.parse()?;
    let mut links = super::PullLinks::default();
    links.insert(
        &id,
        PullLink {
            repo: repository.map(str::parse).transpose()?,
            draft: DraftPull::Open,
        },
    );
    let list = super::rounds_page_linked(&state, Zone::Utc, None, 1, PAGE_SIZE, &links);
    let row = row_of(&list, OLDEST_CLOSED);
    let list_outcome = row
        .split_once("<td data-label=\"Outcome\">")
        .and_then(|(_, tail)| tail.split_once("</td>"))
        .ok_or("list outcome cell missing")?
        .0
        .to_owned();
    let detail = super::round_body_linked(&state, &id, Zone::Utc, None, "", &links).ok_or("round detail missing")?;
    let detail_outcome = detail
        .split_once("<dt>Outcome</dt><dd>")
        .and_then(|(_, tail)| tail.split_once("</dd>"))
        .ok_or("detail outcome missing")?
        .0
        .to_owned();
    Ok((list_outcome, detail_outcome))
}

#[test]
fn merged_outcome_links_to_its_pull_request_on_list_and_detail() -> Result<(), Box<dyn Error>> {
    let outcomes = rendered_outcomes("merged", true, Some("example/project"))?;
    let expected = "<a href=\"https://github.com/example/project/pull/80\">merged</a>";
    assert_eq!(outcomes, (expected.to_owned(), expected.to_owned()));
    Ok(())
}

#[test]
fn outcomes_without_a_merged_pull_request_link_remain_plain_on_both_pages() -> Result<(), Box<dyn Error>> {
    for (outcome, has_pr, repository) in [
        ("merged", true, None),
        ("merged", false, Some("example/project")),
        ("approved", true, Some("example/project")),
        ("abandoned", true, Some("example/project")),
        ("open", false, Some("example/project")),
    ] {
        assert_eq!(
            rendered_outcomes(outcome, has_pr, repository)?,
            (outcome.to_owned(), outcome.to_owned()),
            "outcome={outcome}, has_pr={has_pr}, repository={repository:?}",
        );
    }
    Ok(())
}
