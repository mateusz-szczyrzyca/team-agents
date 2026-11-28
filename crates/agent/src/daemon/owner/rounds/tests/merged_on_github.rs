//! Tests for pull requests merged or closed on GitHub outside the daemon's regular merge flow.

use super::rig::{ONE, Rig, investigator, normal};
use agent_core::config::Secrets;
use agent_core::log::{LogEvent, LogLevel};
use agent_core::state::{Completion, ItemPhase, MergeMode, RoundEnd};
use agent_runtime::history::{HistoryLayer, Reader};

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
            normal("claude-2", "work,sleep"),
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

    rig.stop().await.unwrap();
    rig.github.merged_by_a_human(1);
    let reads_before = rig.github.calls("GET", "/repos/octo/example/pulls/1").len();

    rig.start().await;

    rig.wait_for("poll after restart", || {
        rig.github.calls("GET", "/repos/octo/example/pulls/1").len() > reads_before
    })
    .await;

    rig.item_where("1.1", "done", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;

    rig.notification_with("is merged").await;
    rig.stop().await.unwrap();
    rig.start().await;
    rig.run(&["claude-2"], ONE, MergeMode::Autopilot, None).await;
    rig.wait_for("another publication after the merged announcement and restart", || {
        rig.github.pulls().len() == 2
    })
    .await;
    rig.stop().await.unwrap();

    let count = rig.notifications().iter().filter(|n| n.contains("is merged")).count();
    assert_eq!(count, 1);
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

    let reads_before = rig.github.calls("GET", "/repos/octo/example/pulls/1").len();
    rig.github.closed_by_a_human(1);

    rig.wait_for("poll after PR closure", || {
        rig.github.calls("GET", "/repos/octo/example/pulls/1").len() > reads_before
    })
    .await;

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

#[tokio::test]
async fn a_pr_read_failure_leaves_the_item_in_review_and_retries() {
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
    let layer = HistoryLayer::deferred(LogLevel::Info, rig.history_test_clock(), Secrets::default());
    rig.start_with_log_layer(layer).await;
    let (team, _) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;

    rig.item_where("1.1", "in review", |phase| matches!(phase, ItemPhase::InReview { .. }))
        .await;

    rig.github.fail_calls_to("GET", "/repos/octo/example/pulls/1", 500);

    rig.advance_history_days(1);
    rig.wait_for("logged failure of the merged PR poll", || {
        Reader::open(&rig.home.history_file())
            .unwrap()
            .daemon_logs()
            .unwrap()
            .iter()
            .any(|entry| {
                entry.event() == LogEvent::GithubCallFailed
                    && entry.message() == "a pull request cannot be read: it is looked at again in a while"
            })
    })
    .await;

    let state = rig.state();
    let item = state
        .team(&team)
        .expect("team in state")
        .item("1.1".parse().unwrap())
        .expect("item in team");
    assert!(
        matches!(item.phase(), ItemPhase::InReview { .. }),
        "failed read must leave item in review, was: {:?}",
        item.phase()
    );

    rig.github.answer_calls_to("GET", "/repos/octo/example/pulls/1");
    rig.github.merged_by_a_human(1);

    rig.advance_history_days(1);

    rig.item_where("1.1", "done", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    rig.stop().await.unwrap();
}
