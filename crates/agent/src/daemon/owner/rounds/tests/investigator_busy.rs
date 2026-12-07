//! An investigation request waits while its only investigator coordinates another team, and is served once that team
//! is done.

use std::process::Command;

use agent_core::kinds::Role;
use agent_core::state::{MergeMode, Participant};
use agent_core::status::TaskStatus;

use super::rig::{ONE, Rig, investigator, normal};

#[tokio::test]
async fn a_request_waits_while_its_investigator_coordinates_another_team_and_is_served_once_that_team_is_done() {
    let mut rig = Rig::new(
        &[
            investigator("inv-r1", "sleep,done"),
            investigator("inv-r2", "hold"),
            investigator("inv-r3", "hold"),
            normal("claude-b", "sleep"),
            normal("claude-c", "sleep"),
            normal("claude-d", "sleep"),
            normal("claude-lead", "sleep"),
            normal("claude-1", "inv-add:Help me,sleep"),
        ],
        1,
        true,
    )
    .await;
    rig.start().await;

    // inv-r2 and inv-r3 each coordinate a team of their own and keep working there: they are busy for the whole test.
    let (_, holding_c) = rig
        .run(&["inv-r2", "claude-c"], ONE, MergeMode::NoMerge, Some("inv-r2"))
        .await;
    let (_, holding_d) = rig
        .run(&["inv-r3", "claude-d"], ONE, MergeMode::NoMerge, Some("inv-r3"))
        .await;
    rig.status_is(&holding_c[0], TaskStatus::Running).await;
    rig.status_is(&holding_d[0], TaskStatus::Running).await;

    // inv-r1 coordinates a third team and waits there.
    let (_, other_tasks) = rig
        .run(
            &["inv-r1", "claude-b"],
            "Explain the layout.\n",
            MergeMode::NoMerge,
            Some("inv-r1"),
        )
        .await;
    rig.status_is(&other_tasks[0], TaskStatus::Waiting).await;

    // A team of its own asks for an investigation: every investigator is busy, so the request stays queued.
    let (team, tasks) = rig
        .run(
            &["claude-lead", "claude-1"],
            ONE,
            MergeMode::NoMerge,
            Some("claude-lead"),
        )
        .await;
    rig.wait_for("request queued while the investigators are busy", || {
        bus_status(&rig).as_deref() == Some("queued")
    })
    .await;
    rig.status_is(&tasks[1], TaskStatus::Waiting).await;
    assert!(
        !rig.state()
            .team(&team)
            .unwrap()
            .reviewers()
            .iter()
            .any(|m| m.role() == Some(Role::Investigator)),
        "no investigator may join the team while inv-r1 works in another team"
    );
    assert_eq!(bus_status(&rig).as_deref(), Some("queued"));

    // The other team's coordinator is woken and finishes: inv-r1 is free, and the request is served by it.
    let status = Command::new(super::super::fixture::agentbus_binary())
        .args([
            "send",
            "--dir",
            rig.home.root().join("bus").to_str().unwrap(),
            "--from",
            "claude-b",
            "--to",
            "inv-r1",
            "Your team is finished.",
        ])
        .status()
        .unwrap();
    assert!(status.success());
    rig.status_is(&other_tasks[0], TaskStatus::Done).await;
    let served = rig
        .state_where("the request is served by an investigator of the team", |state| {
            state
                .team(&team)
                .is_some_and(|team| team.reviewers().iter().any(|m| m.role() == Some(Role::Investigator)))
        })
        .await;
    let serving = served
        .team(&team)
        .unwrap()
        .reviewers()
        .iter()
        .find(|m| m.role() == Some(Role::Investigator))
        .unwrap()
        .agent()
        .clone();
    assert!(
        matches!(&serving, Participant::Investigator(name) if *name == "inv-r1".parse().unwrap()),
        "inv-r1, which finished its team, must serve the request: {serving:?}"
    );

    rig.stop().await.unwrap();
}

/// The status of the first investigation request in the bus state file, `None` before the request is written.
fn bus_status(rig: &Rig) -> Option<String> {
    let text = std::fs::read_to_string(rig.home.root().join("bus/state.json")).ok()?;
    let state: serde_json::Value = serde_json::from_str(&text).ok()?;
    state["investigations"]["1"]["status"].as_str().map(str::to_owned)
}
