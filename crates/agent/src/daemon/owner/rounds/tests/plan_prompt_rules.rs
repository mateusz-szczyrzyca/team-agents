//! The rules file of a repository decides whether a first prompt holds the task to a plan: `[plan] bounces` of
//! `rules/example.toml` puts the plan rules into the first prompt of a run of `example`, while the rules of another
//! repository leave it out, as the global `bounces = 0` does.

use super::rig::{ONE, Rig, investigator, normal};
use agent_core::state::MergeMode;

/// The sentence of the plan rules that a first prompt holds when its run is held to a plan.
const PLAN_RULE: &str = "Keep the plan of your task in `.agent/plan.md`";

/// A rig whose global configuration allows no send-back of a plan, with `rules` written as the rules file of `file`.
/// When `other` is set, the configuration also names a second repository `other`, so that its rules file is valid.
async fn rig_with_rules(file: &str, rules: &str, other: bool) -> Rig {
    let rig = Rig::new(
        &[
            normal("claude-1", "sleep"),
            investigator("inv-r1", "done:VERDICT: APPROVE"),
            investigator("inv-r2", "done:VERDICT: APPROVE"),
        ],
        1,
        false,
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

// Rule: `[plan] bounces = 1` in the rules file of `example` holds the first run of `example` to a plan, although the
// global configuration allows none.
#[tokio::test]
async fn the_plan_bounces_of_the_rules_file_put_the_plan_rules_into_the_first_prompt() {
    let mut rig = rig_with_rules("example.toml", "[plan]\nbounces = 1\n", false).await;
    rig.start().await;
    let (_id, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;

    let prompt = rig.prompt(&tasks[0], 1).await;
    rig.stop().await.unwrap();

    assert!(prompt.contains(PLAN_RULE), "{prompt}");
}

// Rule: `[plan] bounces = 1` in the rules file of `other` does not hold the runs of `example` to a plan: their first
// prompt has no plan rules, as with the global `bounces = 0`.
#[tokio::test]
async fn the_plan_bounces_of_another_repositorys_rules_file_leave_the_plan_out() {
    let mut rig = rig_with_rules("other.toml", "[plan]\nbounces = 1\n", true).await;
    rig.start().await;
    let (_id, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;

    let prompt = rig.prompt(&tasks[0], 1).await;
    rig.stop().await.unwrap();

    assert!(!prompt.contains(PLAN_RULE), "{prompt}");
}
