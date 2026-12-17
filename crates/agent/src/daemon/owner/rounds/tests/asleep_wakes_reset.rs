//! A merged or opened pull request of a team clears the team's count of sleeping-team wakes.

use agent_core::ids::{TaskId, TeamId};
use agent_core::protocol::{Client, Command, ControlRequest, Reply, StatusRequest, Target};
use agent_core::state::{ItemPhase, MergeMode, Run, RunEnd, RunState};
use agent_core::status::RunOutcome;

use super::rig::{CHAIN, ONE, Rig, investigator, normal};

/// A reviewer that approves every pull request.
const APPROVING: &str = "verify:VERDICT: APPROVE\\nSUMMARY: fine";

/// Gives `team` two asleep wakes already spent, as a team that slept twice on an earlier item would have.
fn seed_sleep_wakes(rig: &Rig, team: &TeamId) {
    let mut state = rig.state();
    state.escalations_mut().count_asleep_wake(team.clone());
    state.escalations_mut().count_asleep_wake(team.clone());
    std::fs::write(rig.home.state_file(), state.to_json().unwrap()).unwrap();
}

/// Resumes the lead of an approved item and waits until its second run ends asleep, so the team has a quiet task.
async fn resume_lead_and_let_it_sleep(rig: &Rig, lead: &TaskId) {
    rig.state_where("the lead's first run to end", |state| {
        state.find_task(lead).is_some_and(|found| {
            !found.member.runs().is_empty()
                && matches!(found.member.runs().last().map(Run::state), Some(RunState::Ended { .. }))
        })
    })
    .await;
    let reply = crate::client::Connection::connect(&rig.home.socket_file())
        .await
        .unwrap()
        .request(
            Client::Cli,
            Command::Resume(ControlRequest {
                target: Target::Task(lead.clone()),
            }),
        )
        .await;
    match reply {
        Ok(Reply::Applied { .. }) => {}
        Err(crate::client::ClientError::Refused(failure)) if failure.message.contains("it is already going") => {}
        other => panic!("unexpected reply: {other:?}"),
    }
    rig.prompt(lead, 2).await;
    rig.state_where("the lead's second run to end asleep", |state| {
        state.find_task(lead).is_some_and(|found| {
            found.member.runs().len() >= 2
                && matches!(
                    found.member.runs().last().map(Run::state),
                    Some(RunState::Ended {
                        end: RunEnd::Reported {
                            outcome: RunOutcome::Sleeping
                        },
                        ..
                    })
                )
        })
    })
    .await;
}

/// Requests are answered between owner turns, so subsequent observations include another look.
async fn looked_again(rig: &Rig) {
    for _ in 0..3 {
        let reply = crate::client::Connection::connect(&rig.home.socket_file())
            .await
            .unwrap()
            .request(Client::Cli, Command::Status(StatusRequest { target: None }))
            .await
            .unwrap();
        assert!(matches!(reply, Reply::Teams { .. }), "{reply:?}");
    }
}

#[tokio::test]
async fn a_done_lead_clears_the_sleep_wakes_when_the_team_sleeps() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "sleep,work"),
            investigator("inv-r1", APPROVING),
            investigator("inv-r2", APPROVING),
        ],
        5,
        false,
    )
    .await;
    rig.wake_sleeping_teams();
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::NoMerge, None).await;
    let lead = &tasks[0];
    rig.prompt(lead, 2).await;
    rig.state_where("the lead's second run to end done", |state| {
        state.find_task(lead).is_some_and(|found| {
            found.member.runs().len() >= 2
                && matches!(
                    found.member.runs().last().map(Run::state),
                    Some(RunState::Ended {
                        end: RunEnd::Reported {
                            outcome: RunOutcome::Done
                        },
                        ..
                    })
                )
        })
    })
    .await;
    rig.item_where("1.1", "in review or approved", |phase| {
        matches!(phase, ItemPhase::InReview { .. } | ItemPhase::Approved { .. })
    })
    .await;
    rig.stop().await.unwrap();
    seed_sleep_wakes(&rig, &team);
    rig.start().await;
    looked_again(&rig).await;
    rig.stop().await.unwrap();

    assert_eq!(rig.state().escalations().asleep_wakes(&team), 0);
}

#[tokio::test]
async fn a_merged_pull_request_clears_the_sleep_wakes() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work,sleep,sleep"),
            investigator("inv-r1", APPROVING),
            investigator("inv-r2", APPROVING),
        ],
        5,
        false,
    )
    .await;
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], CHAIN, MergeMode::NoMerge, None).await;
    rig.item_where("1.1", "approved", |phase| matches!(phase, ItemPhase::Approved { .. }))
        .await;
    resume_lead_and_let_it_sleep(&rig, &tasks[0]).await;
    rig.stop().await.unwrap();
    seed_sleep_wakes(&rig, &team);
    rig.github.merged_by_a_human(1);
    rig.start().await;
    rig.item_where("1.1", "merged", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    rig.kill().await;

    assert_eq!(rig.state().escalations().asleep_wakes(&team), 0);
}

#[tokio::test]
async fn a_merged_pull_request_saves_the_cleared_sleep_wakes_before_the_daemon_stops() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work,sleep,sleep"),
            investigator("inv-r1", APPROVING),
            investigator("inv-r2", APPROVING),
        ],
        5,
        false,
    )
    .await;
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], CHAIN, MergeMode::NoMerge, None).await;
    rig.item_where("1.1", "approved", |phase| matches!(phase, ItemPhase::Approved { .. }))
        .await;
    resume_lead_and_let_it_sleep(&rig, &tasks[0]).await;
    rig.stop().await.unwrap();
    seed_sleep_wakes(&rig, &team);
    rig.github.merged_by_a_human(1);
    rig.start().await;
    rig.item_where("1.1", "merged", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    let saved = rig.state().escalations().asleep_wakes(&team);
    rig.stop().await.unwrap();

    assert_eq!(saved, 0);
}

#[tokio::test]
async fn an_opened_pull_request_saves_the_cleared_sleep_wakes_before_the_daemon_stops() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "sleep,sleep,work-sleep"),
            investigator("inv-r1", APPROVING),
            investigator("inv-r2", APPROVING),
        ],
        5,
        false,
    )
    .await;
    rig.wake_sleeping_teams();
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::NoMerge, None).await;
    rig.prompt(&tasks[0], 3).await;
    rig.item_where("1.1", "in review or approved", |phase| {
        matches!(phase, ItemPhase::InReview { .. } | ItemPhase::Approved { .. })
    })
    .await;
    let saved = rig.state().escalations().asleep_wakes(&team);
    rig.stop().await.unwrap();

    assert_eq!(saved, 0);
}

#[tokio::test]
async fn an_opened_pull_request_clears_the_sleep_wakes() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "sleep,sleep,work-sleep"),
            investigator("inv-r1", APPROVING),
            investigator("inv-r2", APPROVING),
        ],
        5,
        false,
    )
    .await;
    rig.wake_sleeping_teams();
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::NoMerge, None).await;
    rig.prompt(&tasks[0], 3).await;
    rig.item_where("1.1", "in review or approved", |phase| {
        matches!(phase, ItemPhase::InReview { .. } | ItemPhase::Approved { .. })
    })
    .await;
    rig.kill().await;

    assert_eq!(rig.state().escalations().asleep_wakes(&team), 0);
}

#[tokio::test]
async fn the_next_sleep_after_a_merge_wakes_the_lead_first() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work,sleep,sleep,sleep"),
            investigator("inv-r1", APPROVING),
            investigator("inv-r2", APPROVING),
        ],
        5,
        false,
    )
    .await;
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], CHAIN, MergeMode::NoMerge, None).await;
    rig.item_where("1.1", "approved", |phase| matches!(phase, ItemPhase::Approved { .. }))
        .await;
    resume_lead_and_let_it_sleep(&rig, &tasks[0]).await;
    rig.stop().await.unwrap();
    rig.wake_sleeping_teams();
    seed_sleep_wakes(&rig, &team);
    rig.github.merged_by_a_human(1);
    rig.start().await;
    rig.item_where("1.1", "merged", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    rig.item_where("1.2", "in progress", |phase| {
        matches!(phase, ItemPhase::InProgress { .. })
    })
    .await;
    rig.wait_for("the lead to be woken or the human told about the sleeping team", || {
        rig.runs(&tasks[0]) >= 4
            || rig
                .notifications()
                .iter()
                .any(|text| text.contains("sleeps with item 1.2 unfinished"))
    })
    .await;
    let prompt = if rig.runs(&tasks[0]) >= 4 {
        Some(rig.prompt(&tasks[0], 4).await)
    } else {
        None
    };
    let notifications = rig.notifications();
    let runs = rig.runs(&tasks[0]);
    let log = std::fs::read_to_string(rig.worktree(&tasks[0]).join(".fake-log")).unwrap_or_default();
    rig.stop().await.unwrap();

    assert!(
        prompt
            .as_deref()
            .is_some_and(|text| text.contains("# NOBODY IN YOUR TEAM IS WORKING (team ")),
        "the lead was not woken for the sleeping team; runs: {runs}, prompt: {prompt:?}, log: {log}, notifications: {notifications:?}"
    );
    assert!(
        notifications
            .iter()
            .all(|text| !text.contains("sleeps with item 1.2 unfinished")),
        "{notifications:?}"
    );
}
