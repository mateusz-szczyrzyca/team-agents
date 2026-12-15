//! A reviewer of a per-item pull request is given the gate the harness recorded for the item's own task at the
//! reviewed head, not told to run the gate again because the coordinator, who never gates, has no record (#853).

use agent_core::state::{ItemPhase, MergeMode};

use super::rig::{ONE, Rig, investigator, normal};

/// A per-item team: a coordinator that only sleeps, one member that writes its item, two reviewers that stay silent.
async fn per_item_team() -> Rig {
    let rig = Rig::new(
        &[
            investigator("inv-lead", "sleep"),
            normal("claude-1", "work,sleep"),
            investigator("inv-r1", "sleep"),
            investigator("inv-r2", "sleep"),
        ],
        5,
        true,
    )
    .await;
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    std::fs::write(rig.home.config_file(), format!("{config}publication = \"per-item\"\n")).unwrap();
    rig
}

#[tokio::test]
async fn per_item_reviewers_get_the_members_gate_at_the_reviewed_head() {
    let mut rig = per_item_team().await;
    rig.start().await;
    let (_, tasks) = rig
        .run(&["inv-lead", "claude-1"], ONE, MergeMode::NoMerge, Some("inv-lead"))
        .await;
    let state = rig
        .item_where(
            "1.1",
            "the member's item has its reviews requested",
            |phase| matches!(phase, ItemPhase::InReview { reviews, .. } if reviews.len() == 2),
        )
        .await;
    let reviewers: Vec<_> = state.teams()[0].reviewers().iter().map(|r| r.task().clone()).collect();
    let mut prompts = Vec::new();
    for reviewer in &reviewers {
        prompts.push(rig.prompt(reviewer, 1).await);
    }
    rig.stop().await.unwrap();

    assert!(
        rig.home.gate_record_file(&tasks[1]).exists(),
        "the member's tip gate is recorded"
    );
    assert!(
        !rig.home.gate_record_file(&tasks[0]).exists(),
        "the coordinator never gates"
    );
    for prompt in prompts {
        assert!(prompt.contains("## Harness gate at the reviewed commit"), "{prompt}");
        assert!(prompt.contains("Do not run the gate."), "{prompt}");
        assert!(!prompt.contains("No harness gate record matches"), "{prompt}");
    }
}
