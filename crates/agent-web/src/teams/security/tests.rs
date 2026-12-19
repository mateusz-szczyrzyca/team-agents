//! The people table preserves the roles of independent team participants.

use agent_core::kinds::Role;
use agent_core::local_time::Zone;
use agent_core::state::{Member, Participant, State};

#[test]
fn the_people_table_preserves_security_and_legacy_reviewer_roles() {
    let mut state = State::from_json(include_str!("../../../tests/fixtures/state-teams.json")).unwrap();
    let team_id = "team-20261111-193000-a1b2".parse().unwrap();
    for (task, name, role) in [
        ("task-20261111-153031-k3x9", "inv-security", Some(Role::Security)),
        ("task-20261111-153032-k3x9", "inv-legacy", None),
        (
            "task-20261111-153033-k3x9",
            "inv-investigation",
            Some(Role::Investigator),
        ),
    ] {
        let mut member = Member::new(task.parse().unwrap(), Participant::Investigator(name.parse().unwrap()));
        if let Some(role) = role {
            member = member.with_role(role);
        }
        state.add_reviewer(&team_id, member).unwrap();
    }
    let body = super::team_body_at(&state, &team_id, Zone::Utc, None).unwrap();
    for (name, expected) in [
        ("inv-security", "security"),
        ("inv-legacy", "reviewer"),
        ("inv-investigation", "investigator"),
    ] {
        let prefix = format!("<tr data-member=\"{name}\" data-role=\"");
        let actual = body.split_once(&prefix).unwrap().1.split('"').next().unwrap();
        assert_eq!(actual, expected);
    }
}
