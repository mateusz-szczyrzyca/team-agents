//! Tests for retrying pull request merges refused with 409 "Head branch was modified".

use agent_core::state::{Completion, ItemPhase, MergeMode, RoundEnd};

use super::fake_github::{MergeAnswer, SLUG};
use super::rig::{ONE, Rig, investigator, normal};

const APPROVING: &str = "verify:VERDICT: APPROVE\\nSUMMARY: fine";

#[tokio::test]
async fn a_merge_refused_once_because_the_head_moved_is_merged_at_the_next_poll() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work,sleep"),
            investigator("inv-r1", APPROVING),
            investigator("inv-r2", APPROVING),
        ],
        1,
        false,
    )
    .await;
    rig.github.answer_merges(MergeAnswer::HeadMovedTimes(1));
    rig.start().await;

    let (team, _) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;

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

    let merge_calls = rig.github.calls("PUT", &format!("/repos/{SLUG}/pulls/1/merge")).len();
    assert_eq!(merge_calls, 2, "fake saw 2 merge calls");

    let told: Vec<_> = rig
        .notifications()
        .into_iter()
        .filter(|text| text.contains("could not be merged"))
        .collect();
    assert!(told.is_empty(), "no 'could not be merged' notification: {told:?}");
}

#[tokio::test]
async fn a_merge_refused_three_times_because_the_head_moved_is_told_to_the_human_and_not_tried_again() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work,sleep"),
            investigator("inv-r1", APPROVING),
            investigator("inv-r2", APPROVING),
        ],
        1,
        false,
    )
    .await;
    rig.github.answer_merges(MergeAnswer::HeadMovedTimes(5));
    rig.start().await;

    let (team, _) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;

    // After 3 merge calls one "could not be merged" notification is written.
    rig.notification_with("could not be merged").await;

    let merge_path = format!("/repos/{SLUG}/pulls/1/merge");
    let pull_path = format!("/repos/{SLUG}/pulls/1");
    let merge_calls = rig.github.calls("PUT", &merge_path).len();
    assert_eq!(merge_calls, 3, "expected exactly 3 merge calls when told");

    let reads = rig.github.calls("GET", &pull_path).len();
    rig.wait_for("three further polls of the pull request", || {
        rig.github.calls("GET", &pull_path).len() >= reads + 3
    })
    .await;

    let state = rig.state();
    rig.stop().await.unwrap();

    let team_state = state.team(&team).expect("team in state");
    let item = team_state.item("1.1".parse().unwrap()).expect("item in team");
    assert!(
        matches!(item.phase(), ItemPhase::Approved { .. }),
        "item stays Approved: {:?}",
        item.phase()
    );

    let final_merge_calls = rig.github.calls("PUT", &merge_path).len();
    assert_eq!(
        final_merge_calls, 3,
        "over three further polls the fake sees no fourth call"
    );

    let told: Vec<_> = rig
        .notifications()
        .into_iter()
        .filter(|text| text.contains("could not be merged"))
        .collect();
    assert_eq!(told.len(), 1, "exactly one notification written: {told:?}");
}

#[tokio::test]
async fn a_405_merge_refusal_is_told_at_once_as_before() {
    use std::io::Write as _;
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work,sleep"),
            investigator("inv-r1", APPROVING),
            investigator("inv-r2", APPROVING),
        ],
        1,
        false,
    )
    .await;
    std::fs::OpenOptions::new()
        .append(true)
        .open(rig.home.config_file())
        .unwrap()
        .write_all(b"\n[merge]\nconflict_passes = 0\n")
        .unwrap();
    // 405 with existing message "Pull Request is not mergeable"
    rig.github.answer_merges(MergeAnswer::Refuse(405));
    rig.start().await;

    let (team, _) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;

    rig.notification_with("could not be merged").await;

    let pull_path = format!("/repos/{SLUG}/pulls/1");
    let reads = rig.github.calls("GET", &pull_path).len();
    rig.wait_for("three further polls of the pull request", || {
        rig.github.calls("GET", &pull_path).len() >= reads + 3
    })
    .await;

    let state = rig.state();
    rig.stop().await.unwrap();

    let team_state = state.team(&team).expect("team in state");
    let item = team_state.item("1.1".parse().unwrap()).expect("item in team");
    assert!(
        matches!(item.phase(), ItemPhase::Approved { .. }),
        "item stays Approved: {:?}",
        item.phase()
    );

    let merge_calls = rig.github.calls("PUT", &format!("/repos/{SLUG}/pulls/1/merge")).len();
    assert_eq!(merge_calls, 1, "one merge call, told at once, no retry");
}
