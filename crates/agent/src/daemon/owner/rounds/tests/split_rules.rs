//! The rules file of a repository decides the split limits of its team: `[split] part_limit` of `rules/example.toml`
//! refuses a proposal of `example` and the split prompt of its investigator, while the rules of another repository
//! leave both at the global value.

use super::rig::{ONE, Rig, investigator, normal};
use agent_core::kinds::Role;
use agent_core::state::MergeMode;
use agent_core::status::TaskStatus;

/// A proposal whose two parts estimate 100 lines each.
fn proposal() -> serde_json::Value {
    serde_json::json!({"parent":"1.1", "scope":{"kind":"unchanged"}, "parts":[
        {"title":"First", "delivers":"Independent first deliverable", "checks":"Read first",
         "depends_on":[], "estimate":{"amount":100,"unit":"lines"}},
        {"title":"Second", "delivers":"Independent second deliverable", "checks":"Read second",
         "depends_on":["a"], "estimate":{"amount":100,"unit":"lines"}}
    ]})
}

/// Writes the proposal `name` of the fake coordinator into the rig's home.
fn put(rig: &Rig, name: &str) {
    let dir = rig.home.root().join("fake-proposals");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(format!("{name}.json")), proposal().to_string()).unwrap();
}

/// A rig whose coordinator proposes a split, with `rules` written as the rules file of `file`, and the configuration of
/// a second repository `other` when `other` is set.
async fn rig_with(script: &'static str, file: &str, rules: &str, other: bool) -> Rig {
    let rig = Rig::new(
        &[
            investigator("inv-lead", script),
            normal("claude-1", "sleep"),
            investigator("inv-r1", "done:VERDICT: APPROVE"),
            investigator("inv-r2", "done:VERDICT: APPROVE"),
        ],
        3,
        true,
    )
    .await;
    if other {
        let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
        std::fs::write(
            rig.home.config_file(),
            format!("{config}\n[repos.other]\nbase_branch = \"main\"\ngate = [\"true\"]\n"),
        )
        .unwrap();
    }
    std::fs::create_dir_all(rig.home.root().join("rules")).unwrap();
    std::fs::write(rig.home.root().join("rules").join(file), rules).unwrap();
    put(&rig, "good");
    rig
}

// Rule: `[split] part_limit = 50` in the rules file of `example` refuses a part of 100 lines, and the coordinator is
// told which part is above the limit; the global limit of 1500 would have approved it.
#[tokio::test]
async fn the_part_limit_of_the_rules_file_refuses_a_proposal_of_its_repository() {
    let mut rig = rig_with(
        "proposal:good,sleep",
        "example.toml",
        "[split]\npart_limit = 50\n",
        false,
    )
    .await;
    rig.start().await;
    let (id, tasks) = rig
        .run(&["inv-lead", "claude-1"], ONE, MergeMode::Autopilot, None)
        .await;

    let prompt = rig.prompt(&tasks[0], 2).await;
    let state = rig.state();
    rig.stop().await.unwrap();

    assert!(
        prompt.contains("Part a estimates 100 lines, above the limit of 50"),
        "{prompt}"
    );
    assert_eq!(state.team(&id).unwrap().splits().len(), 0);
}

// Rule: `[split] part_limit = 50` in the rules file of `other` does not refuse the proposal of `example`: the split
// is approved as with the global limit.
#[tokio::test]
async fn the_part_limit_of_another_repositorys_rules_file_does_not_refuse_the_proposal() {
    let mut rig = rig_with(
        "proposal:good,integrate",
        "other.toml",
        "[split]\npart_limit = 50\n",
        true,
    )
    .await;
    rig.start().await;
    let (id, _tasks) = rig
        .run(&["inv-lead", "claude-1"], ONE, MergeMode::Autopilot, None)
        .await;

    let state = rig
        .state_where("the split is approved", |state| {
            state.team(&id).is_some_and(|team| team.splits().len() == 1)
        })
        .await;
    rig.stop().await.unwrap();

    assert_eq!(state.team(&id).unwrap().splits().len(), 1);
}

// Rule: `[split] part_limit = 700` in the rules file of `example` is the limit the split investigator is told.
#[tokio::test]
async fn the_part_limit_of_the_rules_file_is_the_limit_the_split_investigator_is_given() {
    let mut rig = split_investigator_rig("example.toml", "[split]\npart_limit = 700\n", false).await;
    rig.start().await;
    let prompt = split_investigator_prompt(&mut rig).await;
    rig.stop().await.unwrap();

    assert!(prompt.contains("at most 700"), "{prompt}");
    assert!(!prompt.contains("at most 1500"), "{prompt}");
}

// Rule: `[split] part_limit = 700` in the rules file of `other` leaves the split investigator of `example` at the
// global limit of 1500.
#[tokio::test]
async fn the_part_limit_of_another_repositorys_rules_file_leaves_the_split_investigator_at_the_global_limit() {
    let mut rig = split_investigator_rig("other.toml", "[split]\npart_limit = 700\n", true).await;
    rig.start().await;
    let prompt = split_investigator_prompt(&mut rig).await;
    rig.stop().await.unwrap();

    assert!(prompt.contains("at most 1500"), "{prompt}");
    assert!(!prompt.contains("at most 700"), "{prompt}");
}

/// A rig whose lead asks for an investigator split, with `rules` as the rules file `file`.
async fn split_investigator_rig(file: &str, rules: &str, other: bool) -> Rig {
    let rig = Rig::new(
        &[
            normal("claude-lead", "inv-split,sleep"),
            normal("claude-1", "sleep"),
            investigator("inv-r1", "hold"),
            investigator("inv-r2", "hold"),
        ],
        1,
        true,
    )
    .await;
    if other {
        let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
        std::fs::write(
            rig.home.config_file(),
            format!("{config}\n[repos.other]\nbase_branch = \"main\"\ngate = [\"true\"]\n"),
        )
        .unwrap();
    }
    std::fs::create_dir_all(rig.home.root().join("rules")).unwrap();
    std::fs::write(rig.home.root().join("rules").join(file), rules).unwrap();
    rig
}

/// The prompt of the split investigator of the team of `rig`, once it runs.
async fn split_investigator_prompt(rig: &mut Rig) -> String {
    let (team, _) = rig
        .run(
            &["claude-lead", "claude-1"],
            ONE,
            MergeMode::Autopilot,
            Some("claude-lead"),
        )
        .await;
    let state = rig
        .state_where("split investigator running", |state| {
            state.team(&team).is_some_and(|t| {
                t.reviewers()
                    .iter()
                    .any(|m| m.role() == Some(Role::Investigator) && m.status() == TaskStatus::Running)
            })
        })
        .await;
    let task = state
        .team(&team)
        .unwrap()
        .reviewers()
        .iter()
        .find(|m| m.role() == Some(Role::Investigator))
        .unwrap()
        .task()
        .clone();
    rig.prompt(&task, 1).await
}
