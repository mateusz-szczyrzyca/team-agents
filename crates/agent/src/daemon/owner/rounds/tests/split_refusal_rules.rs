//! The rules file of a repository drives the correction limit of a split proposal: `[split] corrections` of
//! `rules/example.toml` is read for a team's proposal on that repository, not the value of `agents.toml`.

use super::rig::{ONE, Rig, investigator, normal};
use agent_core::state::MergeMode;

fn proposal() -> serde_json::Value {
    serde_json::json!({"parent":"1.1", "scope":{"kind":"unchanged"}, "parts":[
        {"title":"First", "delivers":"Independent first deliverable", "checks":"Read first",
         "depends_on":[], "estimate":{"amount":100,"unit":"lines"}},
        {"title":"Second", "delivers":"Independent second deliverable", "checks":"Read second",
         "depends_on":["a"], "estimate":{"amount":100,"unit":"lines"}}
    ]})
}

/// A team whose coordinator runs `script`, with the proposal `good` in the home and the rules of `rules` for
/// repository `example`.
async fn team_with_rules(script: &'static str, rules: &str) -> Rig {
    let rig = rig_of(script).await;
    std::fs::create_dir_all(rig.home.root().join("rules")).unwrap();
    std::fs::write(rig.home.root().join("rules/example.toml"), rules).unwrap();
    rig
}

async fn rig_of(script: &'static str) -> Rig {
    let rig = Rig::new(
        &[
            investigator("inv-lead", script),
            normal("claude-1", "sleep"),
            investigator("inv-r1", "done:VERDICT: APPROVE"),
            investigator("inv-r2", "done:VERDICT: APPROVE"),
        ],
        5,
        true,
    )
    .await;
    let dir = proposal_dir(&rig);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("good.json"), proposal().to_string()).unwrap();
    rig
}

/// The directory the proposal stands in.
fn proposal_dir(rig: &Rig) -> std::path::PathBuf {
    rig.home.root().join("fake-proposals")
}

fn messages(rig: &Rig) -> String {
    std::fs::read_to_string(rig.home.root().join("bus/messages.jsonl")).unwrap_or_default()
}

// Rule: with `[split] corrections = 0` in the repository's rules file the author of a refused line is told once,
// and then left to its status.
#[tokio::test]
async fn with_rules_with_no_corrections_the_author_of_a_refused_line_is_told_once() {
    use agent_core::status::TaskStatus;
    let mut rig = team_with_rules(
        "proposal:good,split-line:1.1@SLEEPING,split-line:1.1@SLEEPING,sleep",
        "[split]\ncorrections = 0\n",
    )
    .await;
    rig.start().await;
    let (_, tasks) = rig
        .run(&["inv-lead", "claude-1"], ONE, MergeMode::Autopilot, None)
        .await;

    rig.prompt(&tasks[0], 3).await;
    rig.status_is(&tasks[0], TaskStatus::Waiting).await;
    let told = messages(&rig)
        .lines()
        .filter(|line| line.contains("Item 1.1 is already split"))
        .count();
    let runs = rig.runs(&tasks[0]);
    rig.stop().await.unwrap();

    assert_eq!(told, 1, "{}", messages(&rig));
    assert_eq!(runs, 3);
}
