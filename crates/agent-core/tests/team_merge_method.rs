//! Compatibility and round trips of a team's persisted GitHub merge method.

use agent_core::config::MergeMethod;
use agent_core::state::Team;

/// The team fixture present on baseline 30ea3581d, before merge methods existed.
const BEFORE_MERGE_METHOD: &str = include_str!("fixtures/team-before-merge-method.json");

#[test]
fn an_old_team_state_reads_as_merge() {
    let team: Team = serde_json::from_str(BEFORE_MERGE_METHOD).unwrap();

    assert_eq!(team.merge_method(), MergeMethod::Merge);
}

#[test]
fn a_recorded_merge_method_survives_a_restart() {
    for method in [MergeMethod::Merge, MergeMethod::Squash] {
        let mut team: Team = serde_json::from_str(BEFORE_MERGE_METHOD).unwrap();
        team.record_merge_method(method);
        let restored: Team = serde_json::from_str(&serde_json::to_string(&team).unwrap()).unwrap();

        assert_eq!(team.merge_method(), method);
        assert_eq!(restored.merge_method(), method);
        assert_eq!(restored, team);
    }
}

#[test]
fn an_unknown_persisted_merge_method_is_refused() {
    let mut value: serde_json::Value = serde_json::from_str(BEFORE_MERGE_METHOD).unwrap();
    value["merge_method"] = serde_json::json!("rebase");

    let error = serde_json::from_value::<Team>(value).unwrap_err();

    assert!(error.is_data(), "{error}");
}

#[test]
fn a_default_merge_team_keeps_the_serialized_field_absent() {
    let team: Team = serde_json::from_str(BEFORE_MERGE_METHOD).unwrap();
    let value = serde_json::to_value(team).unwrap();

    assert_eq!(value.get("merge_method"), None);
}
