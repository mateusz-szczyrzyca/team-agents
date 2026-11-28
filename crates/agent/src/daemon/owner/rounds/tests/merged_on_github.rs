//! Tests for pull requests merged or closed on GitHub outside the daemon's regular merge flow.

use super::rig::{ONE, Rig, investigator, normal};
use agent_core::state::{Completion, ItemPhase, MergeMode, RoundEnd};

#[tokio::test]
async fn a_pr_merged_during_a_fix_pass_completes_its_item_and_closes_the_round() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work,sleep"),
            investigator("inv-r1", "review-reasons"),
            investigator("inv-r2", "review-reasons"),
        ],
        1,
        false,
    )
    .await;
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let task = tasks[0].clone();

    rig.item_where("1.1", "fixing", |phase| matches!(phase, ItemPhase::Fixing { .. }))
        .await;

    rig.github.merged_by_a_human(1);

    let state = rig
        .item_where("1.1", "done", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    rig.stop().await.unwrap();

    let team_state = state.team(&team).expect("team in state");
    let item = team_state.item("1.1".parse().unwrap()).expect("item in team");
    assert!(
        matches!(
            item.phase(),
            ItemPhase::Done {
                completion: Completion::Merged { .. }
            }
        ),
        "item phase: {:?}",
        item.phase()
    );
    let round = team_state.rounds().last().expect("last round");
    assert_eq!(round.ended(), Some(RoundEnd::Merged));

    for i in 1..=rig.runs(&task) {
        let prompt = rig.kept_prompt(&task, i as usize);
        assert!(
            !prompt.contains("the branch has no commit of its own"),
            "prompt contains no commit text: {prompt}"
        );
    }
    for notification in rig.notifications() {
        assert!(
            !notification.contains("the branch has no commit of its own"),
            "notification contains no commit text: {notification}"
        );
    }
}

#[tokio::test]
async fn a_pr_merged_while_in_review_completes_its_item() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work,sleep"),
            investigator("inv-r1", "sleeping"),
            investigator("inv-r2", "sleeping"),
        ],
        1,
        false,
    )
    .await;
    rig.start().await;
    let (team, _) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;

    rig.item_where("1.1", "in review", |phase| matches!(phase, ItemPhase::InReview { .. }))
        .await;

    rig.github.merged_by_a_human(1);

    let state = rig
        .item_where("1.1", "done", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    rig.stop().await.unwrap();

    let item = state
        .team(&team)
        .expect("team in state")
        .item("1.1".parse().unwrap())
        .expect("item in team");
    assert!(
        matches!(
            item.phase(),
            ItemPhase::Done {
                completion: Completion::Merged { .. }
            }
        ),
        "item phase: {:?}",
        item.phase()
    );
}

#[tokio::test]
async fn a_pr_merged_elsewhere_is_announced_once_also_after_a_restart() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work,sleep"),
            investigator("inv-r1", "sleeping"),
            investigator("inv-r2", "sleeping"),
        ],
        1,
        false,
    )
    .await;
    rig.start().await;
    let (_, _) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;

    rig.item_where("1.1", "in review", |phase| matches!(phase, ItemPhase::InReview { .. }))
        .await;

    rig.github.merged_by_a_human(1);

    rig.item_where("1.1", "done", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;

    rig.notification_with("is merged").await;
    let count_before = rig.notifications().iter().filter(|n| n.contains("is merged")).count();
    assert_eq!(count_before, 1);

    rig.stop().await.unwrap();
    rig.start().await;

    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    rig.stop().await.unwrap();

    let count_after = rig.notifications().iter().filter(|n| n.contains("is merged")).count();
    assert_eq!(count_after, 1);
}

#[tokio::test]
async fn a_pr_closed_by_a_human_in_review_is_left_as_it_is() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work,sleep"),
            investigator("inv-r1", "sleeping"),
            investigator("inv-r2", "sleeping"),
        ],
        1,
        false,
    )
    .await;
    rig.start().await;
    let (team, _) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;

    rig.item_where("1.1", "in review", |phase| matches!(phase, ItemPhase::InReview { .. }))
        .await;

    rig.github.closed_by_a_human(1);

    tokio::time::sleep(std::time::Duration::from_millis(500)).await;

    let state = rig.state();
    rig.stop().await.unwrap();

    let item = state
        .team(&team)
        .expect("team in state")
        .item("1.1".parse().unwrap())
        .expect("item in team");
    assert!(
        matches!(item.phase(), ItemPhase::InReview { .. }),
        "closed PR must leave item in review, was: {:?}",
        item.phase()
    );
}
