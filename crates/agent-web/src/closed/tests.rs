//! The closed rule against the fixture teams of `fixture.json`: one team per case.

use std::str::FromStr;

use agent_core::ids::TeamId;
use agent_core::state::State;

use super::is_closed;

/// Four teams of one solo lead: waiting, items done, no items with the lead's DONE, and one item still pending.
const FIXTURE: &str = include_str!("fixture.json");

const WAITING: &str = "team-20261120-100000-w001";
const ITEMS_DONE: &str = "team-20261120-100100-d002";
const ITEMLESS_DONE: &str = "team-20261120-100200-l003";
const PENDING_ITEM: &str = "team-20261120-100300-n004";

/// Whether the fixture team `id` is closed.
fn closed(id: &str) -> bool {
    let state = State::from_json(FIXTURE).expect("fixture is a valid state");
    let id = TeamId::from_str(id).expect("fixture team ID is valid");
    is_closed(state.team(&id).expect("fixture team exists"))
}

#[test]
fn a_team_waiting_for_a_message_is_open() {
    assert!(!closed(WAITING));
}

#[test]
fn a_team_whose_items_are_all_done_and_whose_members_are_at_rest_is_closed() {
    assert!(closed(ITEMS_DONE));
}

#[test]
fn an_itemless_team_is_closed_when_its_lead_said_done() {
    assert!(closed(ITEMLESS_DONE));
}

#[test]
fn a_team_with_an_item_that_is_not_done_is_open() {
    assert!(!closed(PENDING_ITEM));
}
