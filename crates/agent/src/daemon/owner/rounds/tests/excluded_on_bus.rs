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

/// The four agents of a team whose lead only sleeps and whose member runs `scenario`.
fn sleeping_lead_and_member(scenario: &'static str) -> [super::rig::Agent; 4] {
    [
        investigator("inv-lead", "sleep"),
        normal("claude-1", scenario),
        investigator("inv-r1", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
        investigator("inv-r2", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
    ]
}

/// The end of the last run of `task` as the history recorded it, and the daemon log rows of `excluded_not_on_bus`.
fn recorded_end_and_rows(
    rig: &Rig,
    state: &agent_core::state::State,
    task: &agent_core::ids::TaskId,
) -> (agent_core::ids::RunId, RunEnd, Vec<agent_core::log::LogEntry>) {
    let reader = agent_runtime::history::Reader::open(&rig.home.history_file()).unwrap();
    let member = state.find_task(task).unwrap().member;
    let run = member.runs().last().unwrap().id().clone();
    let row = reader.run(&run).unwrap().expect("the run is in the history");
    let end = row.end.expect("the run's end is in the history").value.end;
    let rows = reader
        .daemon_logs()
        .unwrap()
        .into_iter()
        .filter(|entry| entry.event() == agent_core::log::LogEvent::ExcludedNotOnBus)
        .collect();
    (run, end, rows)
}

/// The text of the field `name` of a log row.
fn text_field<'a>(entry: &'a agent_core::log::LogEntry, name: &str) -> &'a str {
    entry
        .fields()
        .get(name)
        .and_then(serde_json::Value::as_str)
        .unwrap_or_else(|| panic!("no text field {name} in {entry:?}"))
}

#[tokio::test]
async fn a_member_that_reports_excluded_without_the_bus_ends_with_no_status() {
    let mut rig = Rig::new(&sleeping_lead_and_member("report-excluded"), 5, true).await;
    rig.wake_sleeping_teams();
    rig.start().await;
    let (_team, tasks) = rig
        .run(&["inv-lead", "claude-1"], ONE, MergeMode::Autopilot, Some("inv-lead"))
        .await;

    let state = status_is_not_running(&rig, &tasks[1]).await;
    rig.stop().await.unwrap();

    let member = state.find_task(&tasks[1]).unwrap().member;
    assert_ne!(member.status(), TaskStatus::Done);
    let (run, end, rows) = recorded_end_and_rows(&rig, &state, &tasks[1]);
    assert_eq!(end, RunEnd::NoStatus { exit_code: None });
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].run(), Some(&run));
    let shown = text_field(&rows[0], "bus_state");
    assert!(
        shown != "excluded" && shown.parse::<agent_runtime::agentbus::MemberState>().is_ok(),
        "the row names the member's state on the bus, got {shown}"
    );
}

#[tokio::test]
async fn a_member_the_coordinator_excluded_is_shown_excluded_by_the_bus_and_ends_done() {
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

    status_is_not_running(&rig, &tasks[0]).await;
    std::fs::write(rig.worktree(&tasks[1]).join(".fake-release-1"), "").unwrap();
    let state = status_is_not_running(&rig, &tasks[1]).await;
    rig.stop().await.unwrap();

    assert_eq!(state.find_task(&tasks[1]).unwrap().member.status(), TaskStatus::Done);
    let (_run, end, rows) = recorded_end_and_rows(&rig, &state, &tasks[1]);
    assert_eq!(
        end,
        RunEnd::Reported {
            outcome: RunOutcome::Excluded
        }
    );
    assert!(rows.is_empty(), "the bus showed the member excluded: {rows:?}");
}

#[tokio::test]
async fn a_member_whose_bus_cannot_be_read_ends_with_no_status() {
    let mut rig = Rig::new(&sleeping_lead_and_member("ready-excluded"), 5, true).await;
    rig.wake_sleeping_teams();
    rig.start().await;
    let (_team, tasks) = rig
        .run(&["inv-lead", "claude-1"], ONE, MergeMode::Autopilot, Some("inv-lead"))
        .await;

    let worktree = rig.worktree(&tasks[1]);
    rig.wait_for("the member to have made its bus calls", || {
        worktree.join(".fake-ready-1").is_file()
    })
    .await;
    // The member's bus calls are over: the daemon alone reads the bus from here on.
    // The bus runs its transactions under the flock of `bus.lock`. One that held it when `not json` was written would
    // save its state by rename over the write and make the file valid again; one that starts after the write fails to
    // load and saves nothing. Writing under the lock waits for the first and precedes the second.
    let bus = rig.home.root().join("bus");
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(bus.join("bus.lock"))
        .unwrap();
    lock.lock().unwrap();
    std::fs::write(bus.join("state.json"), "not json").unwrap();
    drop(lock);
    std::fs::write(worktree.join(".fake-release-1"), "").unwrap();
    let state = status_is_not_running(&rig, &tasks[1]).await;
    rig.stop().await.unwrap();

    let (run, end, rows) = recorded_end_and_rows(&rig, &state, &tasks[1]);
    assert_eq!(end, RunEnd::NoStatus { exit_code: None });
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].run(), Some(&run));
    assert_eq!(text_field(&rows[0], "bus_state"), "unreadable");
}
