//! The lasting stops of the human, as the state keeps them: the removal of a team forgets the stops of its tasks only.

use super::fixtures::{task, team_id, team_of};
use super::*;

/// A state with two teams: team 1 with tasks 1 to 3 and team 2 with tasks 4 to 6.
fn two_teams() -> State {
    let mut state = State::new();
    state.insert_team(team_of(1, 1)).unwrap();
    state.insert_team(team_of(2, 4)).unwrap();
    state
}

#[test]
fn removing_a_team_forgets_the_lasting_stops_of_its_tasks_only() {
    let mut state = two_teams();
    state.add_lasting_stop(task(2));
    state.add_lasting_stop(task(5));

    state.remove_team(&team_id(1));

    assert!(!state.lasting_stop(&task(2)));
    assert!(state.lasting_stop(&task(5)));
}

#[test]
fn removing_an_unknown_team_keeps_every_lasting_stop() {
    let mut state = two_teams();
    state.add_lasting_stop(task(2));

    assert!(state.remove_team(&team_id(9)).is_none());

    assert!(state.lasting_stop(&task(2)));
}
