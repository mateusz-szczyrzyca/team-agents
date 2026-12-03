//! A run that reports `STATUS: EXCLUDED` ends with no status when the bus does not show the member as excluded,
//! or the task is not a member. Item 2.1.

use agent_core::state::{MergeMode, RunEnd, RunState};
use agent_core::status::{RunOutcome, TaskStatus};

use super::rig::{ONE, Rig, investigator, normal};

/// Waits until a task's member has at least `runs` runs that have ended.
async fn status_is_not_running(rig: &Rig, task: &agent_core::ids::TaskId) -> agent_core::state::State {
    rig.state_where(&format!("{task} to finish its run"), |state| {
        state.find_task(task).is_some_and(|found| {
            let member = &found.member;
            member
                .runs()
                .last()
                .is_some_and(|run| matches!(run.state(), RunState::Ended { .. }))
        })
    })
    .await
}

/// R1: A member that reports `STATUS: EXCLUDED` while the bus does not show `Excluded` ends with no status.
#[tokio::test]
async fn member_whose_bus_does_not_show_excluded_ends_with_no_status() {
    let mut rig = Rig::new(
        &[
            investigator("inv-lead", "sleep"),
            normal("claude-1", "report-excluded"),
            investigator("inv-r1", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-r2", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        5,
        true,
    )
    .await;
    rig.wake_sleeping_teams();
    rig.start().await;

    // The lead sleeps; the member runs report-excluded.
    let (_team, tasks) = rig
        .run(&["inv-lead", "claude-1"], ONE, MergeMode::Autopilot, Some("inv-lead"))
        .await;

    // Wait for the member to finish its run.
    let state = status_is_not_running(&rig, &tasks[1]).await;
    rig.stop().await.unwrap();

    let member = state.find_task(&tasks[1]).unwrap().member;
    // Not Done — the task ends with no status line when the bus check fails.
    assert!(
        !matches!(member.status(), TaskStatus::Done),
        "member should not end Done, got {:?}",
        member.status()
    );
    // The run's end should be NoStatus.
    let last_run = member.runs().last().unwrap();
    assert!(
        matches!(
            *last_run.state(),
            RunState::Ended {
                end: RunEnd::NoStatus { .. },
                ..
            }
        ),
        "last run should end with NoStatus, got {:?}",
        last_run.state()
    );
}

/// R1: A member that the coordinator excluded on the bus, and that then reports `STATUS: EXCLUDED`, ends Done.
#[tokio::test]
async fn a_member_the_coordinator_excluded_ends_done() {
    let mut rig = Rig::new(
        &[
            investigator("inv-lead", "exclude:claude-1"),
            normal("claude-1", "held-excluded"),
            investigator("inv-r1", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-r2", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        5,
        true,
    )
    .await;
    rig.wake_sleeping_teams();
    rig.start().await;

    let (_team, tasks) = rig
        .run(&["inv-lead", "claude-1"], ONE, MergeMode::Autopilot, Some("inv-lead"))
        .await;

    // The lead excludes the member on the bus and ends; only then the member is released to report.
    status_is_not_running(&rig, &tasks[0]).await;
    std::fs::write(rig.worktree(&tasks[1]).join(".fake-release-1"), "").unwrap();
    let state = status_is_not_running(&rig, &tasks[1]).await;
    rig.stop().await.unwrap();

    let member = state.find_task(&tasks[1]).unwrap().member;
    assert_eq!(member.status(), TaskStatus::Done);
    let last_run = member.runs().last().unwrap();
    assert!(
        matches!(
            *last_run.state(),
            RunState::Ended {
                end: RunEnd::Reported {
                    outcome: RunOutcome::Excluded
                },
                ..
            }
        ),
        "last run should report EXCLUDED, got {:?}",
        last_run.state()
    );
}

/// R1: A lead that reports `STATUS: EXCLUDED` is not a member, so its run ends with no status.
#[tokio::test]
async fn a_lead_that_reports_excluded_ends_with_no_status() {
    let mut rig = Rig::new(
        &[
            investigator("inv-lead", "report-excluded"),
            normal("claude-1", "sleep"),
            investigator("inv-r1", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-r2", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        5,
        true,
    )
    .await;
    rig.wake_sleeping_teams();
    rig.start().await;

    let (_team, tasks) = rig
        .run(&["inv-lead", "claude-1"], ONE, MergeMode::Autopilot, Some("inv-lead"))
        .await;

    let state = status_is_not_running(&rig, &tasks[0]).await;
    rig.stop().await.unwrap();

    let lead = state.find_task(&tasks[0]).unwrap().member;
    assert!(
        !matches!(lead.status(), TaskStatus::Done),
        "lead should not end Done, got {:?}",
        lead.status()
    );
    let last_run = lead.runs().last().unwrap();
    assert!(
        matches!(
            *last_run.state(),
            RunState::Ended {
                end: RunEnd::NoStatus { .. },
                ..
            }
        ),
        "last run should end with NoStatus, got {:?}",
        last_run.state()
    );
}
