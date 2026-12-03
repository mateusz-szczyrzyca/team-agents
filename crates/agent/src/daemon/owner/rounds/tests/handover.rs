//! Regression coverage for completed fix passes that supplied no commit.

use super::rig::{ONE, Rig, investigator, normal};
use agent_core::state::{ItemPhase, MergeMode};

/// A first-pass finding followed by acceptance of the committed fix.
const CHANGES: &str = "verify:VERDICT: REQUEST_CHANGES\\nFINDINGS\\n1. [MAJOR] TDD-2 src/lib.rs:7 — the case is untested → add coverage\\n   CHECK: read src/lib.rs:7,verify:VERDICT: APPROVE\\nSUMMARY: fixed";
/// A reviewer with no additional findings.
const APPROVE: &str = "verify:VERDICT: APPROVE\\nSUMMARY: fine";

#[tokio::test]
async fn a_claimed_fix_without_a_commit_is_returned_and_the_corrected_commit_is_verified() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work,fix-done,fix-work"),
            investigator("inv-r1", CHANGES),
            investigator("inv-r2", APPROVE),
        ],
        5,
        false,
    )
    .await;
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let correction = rig.prompt(&tasks[0], 3).await;
    rig.item_where("1.1", "merged after the correction", |phase| {
        matches!(phase, ItemPhase::Done { .. })
    })
    .await;
    rig.stop().await.unwrap();

    assert!(correction.contains("FIXED needs a commit"), "{correction}");
    assert!(correction.contains("agent gate"), "{correction}");
    assert_eq!(rig.runs(&tasks[0]), 3);
    assert_eq!(rig.github.reviews(1).len(), 4);
}

#[tokio::test]
async fn repeated_uncommitted_fixes_send_one_notice_naming_the_round_and_recovery_command() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work,fix-done"),
            investigator("inv-r1", CHANGES),
            investigator("inv-r2", APPROVE),
        ],
        5,
        false,
    )
    .await;
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let notice = rig.notification_with("FIXED needs a commit").await;
    for _ in 0..3 {
        let reply = crate::client::Connection::connect(&rig.home.socket_file())
            .await
            .unwrap()
            .request(
                agent_core::protocol::Client::Cli,
                agent_core::protocol::Command::Status(agent_core::protocol::StatusRequest { target: None }),
            )
            .await
            .unwrap();
        assert!(matches!(reply, agent_core::protocol::Reply::Teams { .. }));
    }
    rig.stop().await.unwrap();
    let state = rig.state();
    let round = state.team(&team).unwrap().rounds().last().unwrap();
    assert!(notice.contains(round.id().as_str()), "{notice}");
    assert!(notice.contains(&format!("agent say {}", tasks[0])), "{notice}");
    assert_eq!(
        rig.notifications()
            .iter()
            .filter(|n| n.contains("FIXED needs a commit"))
            .count(),
        1
    );
    assert_eq!(rig.runs(&tasks[0]), 5);
    assert_eq!(rig.github.reviews(1).len(), 2);
}

#[tokio::test]
async fn an_exhausted_handover_reports_its_human_wait_in_the_round_detail() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work,fix-done"),
            investigator("inv-r1", CHANGES),
            investigator("inv-r2", APPROVE),
        ],
        5,
        false,
    )
    .await;
    rig.start().await;
    let (team, _) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.notification_with("FIXED needs a commit").await;
    let round = rig.state().team(&team).unwrap().rounds().last().unwrap().id().clone();
    // The wait began when the round went idle: the end of the latest run of the tasks of the round.
    let began = {
        let state = rig.state();
        let found = state.team(&team).unwrap();
        let tasks = found
            .members_in(&round)
            .into_iter()
            .map(|(_, member)| member)
            .chain(found.crew().roster().into_iter().map(|(_, member)| member));
        tasks
            .flat_map(agent_core::state::Member::runs)
            .filter_map(|run| match run.state() {
                agent_core::state::RunState::Ended { at, .. } => Some(*at),
                agent_core::state::RunState::Running => None,
            })
            .max()
            .unwrap()
    };
    let reply = crate::client::Connection::connect(&rig.home.socket_file())
        .await
        .unwrap()
        .request(
            agent_core::protocol::Client::Cli,
            agent_core::protocol::Command::Show(agent_core::protocol::ShowRequest {
                target: agent_core::protocol::Target::Round(round),
            }),
        )
        .await
        .unwrap();
    rig.stop().await.unwrap();
    let agent_core::protocol::Reply::Round { round } = reply else {
        panic!("expected round detail");
    };
    let value = serde_json::to_value(round).unwrap();
    assert_eq!(
        value.get("waiting").and_then(serde_json::Value::as_str),
        Some(format!(
            "an answer of the human, owed by the human since {}",
            agent_core::local_time::Zone::Utc.stamp(began)
        ))
        .as_deref()
    );
}

/// The first reviewer: one finding, then the acceptance of the lead's explanation of it.
const EXPLAINED_REVIEWS_1: &str = "done:VERDICT: REQUEST_CHANGES\\nFINDINGS\\n1. [MAJOR] TDD-2 src/lib.rs:7 — the case is untested → add coverage\\n   CHECK: read src/lib.rs:7,done:VERDICT: APPROVE\\nFINDING 1: ACCEPTED — the case is covered";
/// The second reviewer: approval, then the acceptance of the explanation.
const EXPLAINED_REVIEWS_2: &str =
    "done:VERDICT: APPROVE,done:VERDICT: APPROVE\\nFINDING 1: ACCEPTED — the case is covered";

#[tokio::test]
async fn a_lead_sent_back_for_a_fix_without_a_commit_may_explain_instead_and_the_review_goes_on() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work,fix-done,fix-explain"),
            investigator("inv-r1", EXPLAINED_REVIEWS_1),
            investigator("inv-r2", EXPLAINED_REVIEWS_2),
        ],
        5,
        false,
    )
    .await;
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let correction = rig.prompt(&tasks[0], 3).await;
    rig.item_where("1.1", "merged after the explanation", |phase| {
        matches!(phase, ItemPhase::Done { .. })
    })
    .await;
    rig.stop().await.unwrap();

    assert!(correction.contains("FIXED needs a commit"), "{correction}");
    assert_eq!(rig.runs(&tasks[0]), 3);
    assert!(!rig.home.questions_file(&tasks[0], std::num::NonZeroU32::MIN).exists());
}

#[tokio::test]
async fn a_lead_held_for_the_human_after_its_send_backs_keeps_the_answer_of_its_pass_taken() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work,fix-done"),
            investigator("inv-r1", CHANGES),
            investigator("inv-r2", APPROVE),
        ],
        5,
        false,
    )
    .await;
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.notification_with("FIXED needs a commit").await;
    rig.stop().await.unwrap();

    let state = rig.state();
    let answered = state
        .team(&team)
        .unwrap()
        .item("1.1".parse().unwrap())
        .unwrap()
        .findings()
        .unwrap()
        .disputes()
        .unwrap()
        .answered_pass;
    assert_eq!(rig.runs(&tasks[0]), 5);
    assert_ne!(
        answered, 0,
        "a lead with no run left to read a new answer must not be asked for one"
    );
}
