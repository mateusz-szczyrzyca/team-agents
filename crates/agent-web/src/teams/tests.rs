//! The teams pages against the fixture state of the team tests.

use std::str::FromStr;

use agent_core::ids::TeamId;
use agent_core::local_time::Zone;
use agent_core::state::State;

use super::{team_body, teams_body};

/// The state written before the splits: an open team with a waiting coordinator, a solo team with a closed round and
/// a question, and a stopped solo team whose round is closed.
const FIXTURE: &str = include_str!("../../tests/fixtures/state-teams.json");

const OPEN: &str = "team-20261111-193000-a1b2";
const WITH_QUESTION: &str = "team-20261111-194500-c3d4";
const STOPPED: &str = "team-20261111-200000-e5f6";

/// The fixture state, read as the daemon wrote it.
fn fixture() -> State {
    State::from_json(FIXTURE).expect("fixture is a valid state")
}

/// The list page of the fixture state.
fn list() -> String {
    teams_body(&fixture(), Zone::Utc)
}

/// The page of one team of the fixture state.
fn page(id: &str) -> String {
    let id = TeamId::from_str(id).expect("fixture team ID is valid");
    team_body(&fixture(), &id, Zone::Utc).expect("fixture team exists")
}

#[test]
fn the_list_puts_open_teams_first_and_closed_teams_last() {
    let body = list();
    let positions: Vec<usize> = [OPEN, WITH_QUESTION, STOPPED]
        .iter()
        .map(|id| body.find(&format!("data-team=\"{id}\"")).expect("each team has a row"))
        .collect();
    assert!(positions.windows(2).all(|pair| pair[0] < pair[1]));
}

#[test]
fn a_closed_team_is_marked_closed_and_an_open_one_is_not() {
    let body = list();
    assert!(body.contains(&format!("data-team=\"{OPEN}\" data-state=\"open\"")));
    assert!(body.contains(&format!("data-team=\"{STOPPED}\" data-state=\"closed\"")));
}

#[test]
fn a_list_row_links_its_open_round_and_its_members() {
    let body = list();
    assert!(body.contains("href=\"/round/round-20261111-193900-p7w3\""));
    assert!(body.contains("href=\"/model/inv-opus\""));
    assert!(body.contains(&format!("href=\"/team/{OPEN}\"")));
}

#[test]
fn the_team_page_links_every_member_of_the_crew() {
    let state = fixture();
    let id = TeamId::from_str(OPEN).expect("fixture team ID is valid");
    let team = state.team(&id).expect("fixture team exists");
    let body = page(OPEN);
    for (_, member) in team.crew().roster() {
        let agent = member.agent().name();
        assert!(
            body.contains(&format!("href=\"/model/{agent}\"")),
            "member {agent} has no link"
        );
    }
}

#[test]
fn the_team_page_lists_items_with_status_and_rounds_with_their_pull_requests() {
    let body = page(OPEN);
    assert!(body.contains("data-item=\"1.2\""));
    assert!(body.contains("data-item=\"1.3\""));
    assert!(body.contains("PR #80"));
    assert!(body.contains("href=\"/round/round-20261111-193005-m4k2\""));
}

#[test]
fn an_unknown_team_has_no_page() {
    let id = TeamId::from_str("team-20261111-000000-zzzz").expect("well-formed ID");
    assert_eq!(team_body(&fixture(), &id, Zone::Utc), None);
}

#[test]
fn the_team_page_shows_the_plan_of_each_item() {
    let body = page(OPEN);
    assert!(body.contains("Do it."), "the plan of item 1.2 is missing");
}
