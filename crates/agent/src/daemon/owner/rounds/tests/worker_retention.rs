//! A real fake-agent run that drops a seeded task step is corrected in the same session.

use agent_core::state::{MergeMode, PlanReason};
use agent_core::status::TaskStatus;

use super::rig::{Rig, investigator, normal};

#[tokio::test]
async fn worker_retention_drop_requeues_same_agent_with_task_file_correction() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "plan-done:drop,sleep"),
            investigator("inv-r1", "sleep"),
            investigator("inv-r2", "sleep"),
        ],
        5,
        false,
    )
    .await;
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    std::fs::write(
        rig.home.config_file(),
        config.replace("[plan]\nbounces = 0", "[plan]\nbounces = 3"),
    )
    .unwrap();
    std::fs::create_dir_all(rig.home.root().join("fake-plans")).unwrap();
    std::fs::write(
        rig.home.root().join("fake-plans/drop.md"),
        "2. Own work\n[x] 2.1 Finish it\n    For: R1\n",
    )
    .unwrap();
    rig.start().await;
    let (_, tasks) = rig.run(
        &["claude-1"],
        "Keep the task step.\n\n1. Work\n[ ] 1.1 Item\n    Worker steps:\n    - W1 Write żółć\n      Files: docs/log.md\n      Check: true\n",
        MergeMode::NoMerge,
        None,
    ).await;
    let task = &tasks[0];
    let state = rig
        .state_where("completed run settled", |state| {
            let member = state.find_task(task).unwrap().member;
            member.status() == TaskStatus::Waiting
                || member.status() == TaskStatus::Done
                || member.status() == TaskStatus::Questions
                || member.status() == TaskStatus::Failed
        })
        .await;
    rig.stop().await.unwrap();
    let member = state.find_task(task).unwrap().member;
    assert_eq!(member.plan().unwrap().sent_back(), 1);
    assert_eq!(member.runs().len(), 2);
    assert_eq!(
        member.agent(),
        &agent_core::state::Participant::Normal("claude-1".parse().unwrap())
    );
    let [first, second] = member.runs() else {
        panic!("expected two runs");
    };
    assert!(first.session().is_some());
    assert_eq!(first.session(), second.session());
    let prompt = rig.kept_prompt(task, 2);
    assert!(
        prompt.contains("Step 1.1 came from the task file: keep it, or give it up with `[-]` and the reason"),
        "{prompt}"
    );
    assert_eq!(member.plan().unwrap().pending(), None);
    // The correction reason round-trips through JSON.
    let reason = PlanReason::WorkerStepDropped("1.1".parse().unwrap());
    assert_eq!(
        serde_json::from_str::<PlanReason>(&serde_json::to_string(&reason).unwrap()).unwrap(),
        reason
    );
}

#[tokio::test]
async fn the_send_back_of_a_dropped_seeded_step_shows_its_seeded_title() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "plan-done:drop,sleep"),
            investigator("inv-r1", "sleep"),
            investigator("inv-r2", "sleep"),
        ],
        5,
        false,
    )
    .await;
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    std::fs::write(
        rig.home.config_file(),
        config.replace("[plan]\nbounces = 0", "[plan]\nbounces = 3"),
    )
    .unwrap();
    std::fs::create_dir_all(rig.home.root().join("fake-plans")).unwrap();
    std::fs::write(
        rig.home.root().join("fake-plans/drop.md"),
        "2. Own work\n[x] 2.1 Finish it\n    For: R1\n",
    )
    .unwrap();
    rig.start().await;
    let (_, tasks) = rig
        .run(
            &["claude-1"],
            "Keep the task step.\n\n1. Work\n[ ] 1.1 Item\n    Worker steps:\n    - W1 Write żółć\n      Files: docs/log.md\n      Check: true\n",
            MergeMode::NoMerge,
            None,
        )
        .await;
    let task = &tasks[0];
    let _state = rig
        .state_where("completed run settled", |state| {
            let member = state.find_task(task).unwrap().member;
            member.status() == TaskStatus::Waiting
                || member.status() == TaskStatus::Done
                || member.status() == TaskStatus::Questions
                || member.status() == TaskStatus::Failed
        })
        .await;
    rig.stop().await.unwrap();
    let prompt = rig.kept_prompt(task, 2);
    assert!(prompt.contains("Step 1.1 came from the task file"), "{prompt}");
    assert!(prompt.lines().any(|line| line == "Write żółć"), "{prompt}");
}
