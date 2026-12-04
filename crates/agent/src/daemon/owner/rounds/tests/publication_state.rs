//! `agent run` records the publication mode of the repository in the team it creates, as `state.json` shows it.

use agent_core::ids::TeamId;
use agent_core::state::MergeMode;

use super::rig::{PARALLEL, Rig, investigator, normal};

/// Starts a daemon whose repository `example` has the extra lines `repo_lines`, runs a two-member team on it and
/// returns the team's object as `state.json` holds it.
async fn saved_team(repo_lines: &str) -> serde_json::Value {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "sleep"),
            normal("claude-2", "sleep"),
            investigator("inv-r1", "sleep"),
            investigator("inv-r2", "sleep"),
        ],
        1,
        false,
    )
    .await;
    // The table `[repos.example]` is the last of the rig's configuration: these lines belong to it.
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    std::fs::write(rig.home.config_file(), format!("{config}{repo_lines}")).unwrap();
    rig.start().await;

    let (team, _tasks) = rig
        .run(&["claude-1", "claude-2"], PARALLEL, MergeMode::Autopilot, None)
        .await;
    rig.state_where("the team is saved", |state| state.team(&team).is_some())
        .await;
    rig.stop().await.unwrap();

    team_in(&std::fs::read_to_string(rig.home.state_file()).unwrap(), &team)
}

/// The object of `team` in the text of `state.json`.
fn team_in(text: &str, team: &TeamId) -> serde_json::Value {
    let state: serde_json::Value = serde_json::from_str(text).unwrap();
    state["teams"]
        .as_array()
        .unwrap()
        .iter()
        .find(|saved| saved["id"] == team.as_str())
        .unwrap()
        .clone()
}

// Rule: a repository with `publication = "per-item"` gives the team that `agent run` makes the mode `per-item`.
#[tokio::test]
async fn agent_run_records_the_per_item_mode_of_its_repository_in_the_state() {
    let team = saved_team("publication = \"per-item\"\n").await;

    assert_eq!(team["publication"], "per-item", "{team:#}");
}

// Rule: without the key the team publishes through the lead's integration branch and `state.json` has no
// `publication` key, as before the mode existed.
#[tokio::test]
async fn agent_run_without_the_key_saves_a_team_with_no_publication_key() {
    let team = saved_team("").await;

    assert!(team.get("id").is_some(), "{team:#}");
    assert_eq!(team.get("publication"), None, "{team:#}");
}
