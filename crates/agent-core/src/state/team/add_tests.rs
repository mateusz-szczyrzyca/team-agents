//! Growing a crew: a member added to a team or to a solo agent, and the duplicates and wrong tiers refused.
use super::*;
use crate::state::fixtures::{at, inv, member, normal, run, task, worker};
use crate::state::values::SessionId;

/// A team of coordinator `a` (task 1), member `b` (task 2) and worker `w` (task 3).
fn team_of_two() -> Crew {
    Crew::team(TeamMembers {
        coordinator: member(1, normal("a")),
        members: vec![member(2, normal("b"))],
        workers: vec![member(3, worker("w"))],
    })
    .unwrap()
}

/// The roles and tasks of a crew in the order of its roster.
fn roster_of(crew: &Crew) -> Vec<(Role, TaskId)> {
    crew.roster()
        .into_iter()
        .map(|(role, member)| (role, member.task().clone()))
        .collect()
}

#[test]
fn adding_to_a_team_appends_a_member() {
    let mut crew = team_of_two();

    let grown = crew.add_member(member(4, normal("c"))).unwrap();

    assert_eq!(
        grown,
        CrewGrown {
            became_coordinator: false
        }
    );
    assert_eq!(
        roster_of(&crew),
        vec![
            (Role::Coordinator, task(1)),
            (Role::Member, task(2)),
            (Role::Member, task(4)),
            (Role::Worker, task(3)),
        ]
    );
}

#[test]
fn adding_to_a_solo_makes_it_the_coordinator_with_the_same_task() {
    let mut solo = member(1, normal("a"));
    solo.begin_run(run(1), at(10), Some("sess-1".parse::<SessionId>().unwrap()))
        .unwrap();
    let mut crew = Crew::solo(solo.clone()).unwrap();

    let grown = crew.add_member(member(2, normal("b"))).unwrap();

    assert_eq!(
        grown,
        CrewGrown {
            became_coordinator: true
        }
    );
    assert_eq!(
        crew.coordinator(),
        Some(&solo),
        "the solo agent keeps its task, runs and session"
    );
    assert_eq!(
        roster_of(&crew),
        vec![(Role::Coordinator, task(1)), (Role::Member, task(2))]
    );
}

#[test]
fn adding_an_agent_already_in_the_crew_is_a_duplicate() {
    let mut crew = team_of_two();

    let err = crew.add_member(member(4, normal("b"))).unwrap_err();

    assert_eq!(err, CrewError::DuplicateAgent { agent: normal("b") });
    assert_eq!(roster_of(&crew).len(), 3, "a refused member is not added");
    let mut solo = Crew::solo(member(1, normal("a"))).unwrap();
    assert_eq!(
        solo.add_member(member(2, normal("a"))).unwrap_err(),
        CrewError::DuplicateAgent { agent: normal("a") }
    );
    assert_eq!(roster_of(&solo), vec![(Role::Solo, task(1))]);
}

#[test]
fn adding_a_task_already_in_the_crew_is_a_duplicate() {
    let mut crew = team_of_two();

    let err = crew.add_member(member(2, normal("c"))).unwrap_err();

    assert_eq!(err, CrewError::DuplicateTask { task: task(2) });
    assert_eq!(roster_of(&crew).len(), 3, "a refused member is not added");
}

#[test]
fn adding_a_worker_is_a_wrong_tier() {
    let mut crew = team_of_two();

    let err = crew.add_member(member(4, worker("x"))).unwrap_err();

    assert_eq!(
        err,
        CrewError::WrongTier {
            task: task(4),
            role: Role::Member,
            tier: Tier::Worker,
        }
    );
    assert_eq!(roster_of(&crew).len(), 3, "a refused member is not added");
}

#[test]
fn adding_an_investigator_to_a_solo_makes_a_team_with_it_as_member() {
    let mut crew = Crew::solo(member(1, normal("a"))).unwrap();

    crew.add_member(member(2, inv("r"))).unwrap();

    assert_eq!(
        roster_of(&crew),
        vec![(Role::Coordinator, task(1)), (Role::Member, task(2))]
    );
}

/// A solo crew as the daemon wrote it before `agent add`: its fixture is the text the state holds.
const TODAY_SOLO: &str = r#"{"kind":"solo","member":{"task":"task-20261111-153001-k3x9","agent":{"tier":"normal","name":"a"},"status":"queued","runs":[],"questions":[],"plan":{"sent_back":0,"granted":0,"stage":"open"},"plan_judging":true}}"#;

#[test]
fn a_grown_solo_team_survives_a_round_trip() {
    let solo: Crew = serde_json::from_str(TODAY_SOLO).unwrap();
    assert_eq!(
        serde_json::to_value(&solo).unwrap(),
        serde_json::from_str::<serde_json::Value>(TODAY_SOLO).unwrap(),
        "today's solo crew is written as it was read"
    );
    let mut crew = solo;
    crew.add_member(member(2, normal("b"))).unwrap();
    assert_eq!(roster_of(&crew).len(), 2, "the solo crew grew into a team");

    let grown = serde_json::to_string(&crew).unwrap();
    let back: Crew = serde_json::from_str(&grown).unwrap();

    assert_eq!(back, crew);
    assert_eq!(serde_json::to_string(&back).unwrap(), grown);
}
