//! Task-authored worker steps reach the worktree before the first fake CLI runs.

use agent_core::state::{MergeMode, PlanKeeping};
use agent_core::status::TaskStatus;

use super::rig::{Rig, git, investigator, normal};

/// The two steps supplied by the task author, including a dependency.
const LIST: &str = "Seed the work.\n\n1. Work\n[ ] 1.1 Add events\n    Worker steps:\n    - W1 Write żółć\n      Files: docs/log.md\n      Check: grep -q worker_step_given docs/log.md\n    - W2 Write keys\n      Files: config/agents.example.toml\n      Check: grep -q steps_per_task config/agents.example.toml\n      After: W1\n";

/// The exact initial plan the CLI must see.
const SEEDED: &str = "Item 1.1: Add events. Add your own stages after stage 1.\n\n1. Worker steps\n[ ] 1.1 Write żółć\n    Files: docs/log.md\n    Check: grep -q worker_step_given docs/log.md\n    By: worker\n[ ] 1.2 Write keys\n    Files: config/agents.example.toml\n    Check: grep -q steps_per_task config/agents.example.toml\n    By: worker\n    After: 1.1\n";

/// Records the plan observed by each real fake-CLI process, even when it is absent.
const OBSERVE: &str = r#"set -eu
out="$(dirname "$0")/observed"
if test -f "$out"; then out="$out-again"; fi
if test -f .agent/plan.md; then cp .agent/plan.md "$out"; else printf 'missing' > "$out"; fi
"#;

/// Runs a failing fake so no completed-plan policy or publication affects these launch assertions.
async fn rig() -> Rig {
    let rig = Rig::new(
        &[
            normal("claude-1", "script-failed-tool:observe,script-failed-tool:observe"),
            investigator("inv-r1", "done"),
            investigator("inv-r2", "done"),
        ],
        5,
        false,
    )
    .await;
    std::fs::create_dir_all(rig.home.root().join("fake-scripts")).unwrap();
    std::fs::write(rig.home.root().join("fake-scripts/observe.sh"), OBSERVE).unwrap();
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    std::fs::write(
        rig.home.config_file(),
        format!("{config}\n[replacement]\nnew_sessions = 0\nmode = \"off\"\n"),
    )
    .unwrap();
    rig
}

#[tokio::test]
async fn first_cli_sees_seeded_steps_and_later_run_does_not_reseed_missing_plan() {
    let mut rig = rig().await;
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], LIST, MergeMode::NoMerge, None).await;
    let task = &tasks[0];
    let observed = rig.home.root().join("fake-scripts/observed");
    rig.wait_for("first CLI observation", || observed.exists()).await;
    let actual = std::fs::read_to_string(observed).unwrap();
    // Stop before asserting so the daemon is always joined, including on the RED run.
    rig.state_where("failed first run", |s| {
        s.find_task(task).unwrap().member.status() == TaskStatus::Failed
    })
    .await;
    rig.stop().await.unwrap();
    assert_eq!(actual, SEEDED);
    let state = rig.state();
    let steps = state
        .find_task(task)
        .unwrap()
        .member
        .plan()
        .map(PlanKeeping::seeded_steps)
        .unwrap();
    assert_eq!(
        steps
            .iter()
            .map(|s| (s.id.to_string(), s.title.as_str()))
            .collect::<Vec<_>>(),
        vec![("1.1".into(), "Write żółć"), ("1.2".into(), "Write keys")]
    );
    std::fs::remove_file(rig.worktree(task).join(".agent/plan.md")).unwrap();
    rig.start().await;
    rig.resume(task).await;
    let again = rig.home.root().join("fake-scripts/observed-again");
    rig.wait_for("second CLI observation", || again.exists()).await;
    rig.state_where("failed second run", |s| {
        s.find_task(task).unwrap().member.runs().len() == 2
            && s.find_task(task).unwrap().member.status() == TaskStatus::Failed
    })
    .await;
    rig.stop().await.unwrap();
    assert_eq!(std::fs::read_to_string(again).unwrap(), "missing");
    assert_eq!(
        rig.state()
            .find_task(task)
            .unwrap()
            .member
            .plan()
            .unwrap()
            .seeded_steps()
            .len(),
        2
    );
}

#[tokio::test]
async fn first_cli_keeps_an_existing_plan_byte_for_byte() {
    let mut rig = rig().await;
    let original = "Keep my plan.\n\n1. Own stage\n[>] 1.3 Existing title\n";
    std::fs::create_dir_all(rig.repo.join(".agent")).unwrap();
    std::fs::write(rig.repo.join(".agent/plan.md"), original).unwrap();
    git(&rig.repo, &["add", ".agent/plan.md"]);
    git(&rig.repo, &["commit", "-qm", "Keep an existing plan"]);
    git(&rig.repo, &["push", "-q", "origin", "main"]);
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], LIST, MergeMode::NoMerge, None).await;
    let observed = rig.home.root().join("fake-scripts/observed");
    rig.wait_for("existing plan observation", || observed.exists()).await;
    rig.state_where("failed existing-plan run", |s| {
        s.find_task(&tasks[0]).unwrap().member.status() == TaskStatus::Failed
    })
    .await;
    rig.stop().await.unwrap();
    assert_eq!(std::fs::read_to_string(observed).unwrap(), original);
    assert_eq!(
        std::fs::read_to_string(rig.worktree(&tasks[0]).join(".agent/plan.md")).unwrap(),
        original
    );
    assert_eq!(
        rig.state()
            .find_task(&tasks[0])
            .unwrap()
            .member
            .plan()
            .unwrap()
            .seeded_steps(),
        []
    );
}
