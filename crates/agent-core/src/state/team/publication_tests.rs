//! The publication mode of a team: chosen at its creation, kept in its state, absent from the state of a team in the
//! default mode.

use super::*;
use crate::config::PublicationMode;
use crate::state::fixtures::{at, member, normal, team_id};
use crate::state::{Crew, MergeMode, TaskListText, TeamMembers};

/// A team of the lead and one member, with one item, as the team is formed.
fn new_team() -> Team {
    Team::new(
        team_id(1),
        "example".parse().unwrap(),
        at(0),
        MergeMode::Autopilot,
        TaskListText::new("Brief.\n\n1. Feature\n[ ] 1.1 Item\n".into()).unwrap(),
        Crew::team(TeamMembers {
            coordinator: member(1, normal("lead")),
            members: vec![member(2, normal("member"))],
            workers: vec![],
        })
        .unwrap(),
    )
}

// Rule: a team is integration-published unless it was created with another mode.
#[test]
fn a_new_team_publishes_through_the_integration_branch() {
    assert_eq!(new_team().publication(), PublicationMode::Integration);
}

// Rule: the mode a team is created with is kept and read back from its state.
#[test]
fn a_per_item_team_keeps_its_mode_through_a_restart() {
    let mut team = new_team();
    team.record_publication(PublicationMode::PerItem);
    assert_eq!(team.publication(), PublicationMode::PerItem);

    let restored: Team = serde_json::from_str(&serde_json::to_string(&team).unwrap()).unwrap();

    assert_eq!(restored.publication(), PublicationMode::PerItem);
    assert_eq!(restored, team);
}

// Rule: a team in the default mode writes no publication key, so its state is what it was before the mode existed.
#[test]
fn an_integration_team_writes_no_publication_key() {
    let value = serde_json::to_value(new_team()).unwrap();

    assert!(value.get("publication").is_none(), "{value}");
}

// Rule: a state written before the mode existed loads as an integration team.
#[test]
fn a_team_before_the_mode_loads_as_integration() {
    let team: Team =
        serde_json::from_str(include_str!("../../../tests/fixtures/team-before-publication.json")).unwrap();

    assert_eq!(team.publication(), PublicationMode::Integration);
}

// Rule: a stored mode is one of the two names; any other value is refused.
#[test]
fn a_stored_mode_that_is_unknown_is_refused() {
    let mut value = serde_json::to_value(new_team()).unwrap();
    value["publication"] = serde_json::json!("both");

    let error = serde_json::from_value::<Team>(value).unwrap_err();

    assert!(error.is_data(), "{error}");
}
