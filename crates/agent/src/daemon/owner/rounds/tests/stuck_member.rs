//! A member that sleeps with its item unfinished while its lead works is told how the crew stands; when that does not
//! help its lead is told, and then the human.

use agent_core::ids::{Clock, TaskId, TeamId};
use agent_core::kinds::Role;
use agent_core::protocol::{Client, Command, GateRequest, Reply, StatusRequest};
use agent_core::state::{MergeMode, RunEnd, RunState};
use agent_core::status::{RunOutcome, TaskStatus};

use super::rig::{ONE, PARALLEL, Rig, investigator, normal};

/// What a member is told, by its first words.
const MEMBER_TOLD: &str = "You have slept for ";

/// What a lead is told, by the words that follow the member's name.
const LEAD_TOLD: &str = " has slept for ";

/// A look of the daemon at its teams, so that what the clock changed since the last one is acted on.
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

/// The messages the harness put on the bus, as (recipient, text) pairs, in the order they were sent.
fn harness_messages(rig: &Rig) -> Vec<(String, String)> {
    let Ok(text) = std::fs::read_to_string(rig.home.root().join("bus/messages.jsonl")) else {
        return Vec::new();
    };
    // Only whole lines: the daemon under test may still be writing the last one (#914).
    text.split_inclusive('\n')
        .filter(|line| line.ends_with('\n'))
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .filter(|message| message["from"] == "agentbus")
        .map(|message| {
            (
                message["to"].as_str().unwrap().to_owned(),
                message["text"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

/// How many messages with `needle` the harness sent to `agent`.
fn told(rig: &Rig, agent: &str, needle: &str) -> usize {
    harness_messages(rig)
        .iter()
        .filter(|(to, text)| to == agent && text.contains(needle))
        .count()
}

/// The first message with `needle` that the harness sent to `agent`, once there is one.
async fn message_to(rig: &Rig, agent: &str, needle: &str) -> String {
    rig.wait_for(&format!("a message of the harness to {agent} with {needle:?}"), || {
        told(rig, agent, needle) > 0
    })
    .await;
    harness_messages(rig)
        .into_iter()
        .find(|(to, text)| to == agent && text.contains(needle))
        .unwrap()
        .1
}

/// Lets a task of the rig that holds its run wait as long as the clock goes: the watchdog does not take it for hung.
fn patient(rig: &Rig) {
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    assert!(config.contains("hang_minutes = 1\n"), "{config}");
    std::fs::write(
        rig.home.config_file(),
        config.replace("hang_minutes = 1\n", "hang_minutes = 100000\n"),
    )
    .unwrap();
}

/// How long a team may sleep in the tests that need the crew to have settled before a member is told how it stands.
const MAY_SLEEP_MINUTES: i64 = 30;

/// Lets a team sleep `MAY_SLEEP_MINUTES` before a member is acted on, so that the test, not the speed of the clock,
/// decides when it is.
fn may_sleep_long(rig: &Rig) {
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    assert!(config.contains("asleep_minutes = 1\n"), "{config}");
    std::fs::write(
        rig.home.config_file(),
        config.replace(
            "asleep_minutes = 1\n",
            &format!("asleep_minutes = {MAY_SLEEP_MINUTES}\n"),
        ),
    )
    .unwrap();
}

/// Lets the clock of the rig run on by `MAY_SLEEP_MINUTES`, a second at a reading.
fn let_a_sleep_pass(rig: &Rig) {
    for _ in 0..(MAY_SLEEP_MINUTES * 60) {
        rig.clock_of().now();
    }
}

/// Makes the gate of `rig` wait for `marker` before it ends, so that a gate asked for stays open while the test looks.
fn gate_waits_for(rig: &Rig, marker: &std::path::Path) {
    let script = format!("while [ ! -f {} ]; do sleep 0.05; done", marker.display());
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    let old_gate = "gate = [\"sh\", \"-c\", \"test ! -e gate-fails\"]";
    let new_gate = format!("gate = [\"sh\", \"-c\", {script:?}]");
    assert!(config.contains(old_gate), "{config}");
    std::fs::write(rig.home.config_file(), config.replace(old_gate, &new_gate)).unwrap();
}

/// A team of a lead that works and two members of the given scenarios, each with an item of its own, and the reviewers
/// that say nothing; a team may sleep one minute.
async fn crew(first: &'static str, second: &'static str) -> Rig {
    let rig = Rig::new(
        &[
            normal("claude-lead", "hold"),
            normal("claude-1", first),
            normal("claude-2", second),
            investigator("inv-r1", "sleep"),
            investigator("inv-r2", "sleep"),
        ],
        5,
        true,
    )
    .await;
    patient(&rig);
    rig.wake_sleeping_teams();
    rig
}

/// Starts the team of `crew` and returns it with the tasks: the lead, then the members.
async fn started(rig: &mut Rig) -> (TeamId, Vec<TaskId>) {
    rig.start().await;
    rig.run(
        &["claude-lead", "claude-1", "claude-2"],
        PARALLEL,
        MergeMode::Autopilot,
        Some("claude-lead"),
    )
    .await
}

// Rule: two members that sleep, each for the other, while the lead works, are each told once that the other sleeps too.
#[tokio::test]
async fn two_members_that_sleep_with_their_items_while_the_lead_works_are_each_told_once() {
    let mut rig = crew("sleep", "sleep").await;
    may_sleep_long(&rig);
    let (_, tasks) = started(&mut rig).await;
    rig.status_is(&tasks[1], TaskStatus::Waiting).await;
    rig.status_is(&tasks[2], TaskStatus::Waiting).await;
    let_a_sleep_pass(&rig);

    let first = message_to(&rig, "claude-1", MEMBER_TOLD).await;
    let second = message_to(&rig, "claude-2", MEMBER_TOLD).await;
    rig.wait_for("the lead was told of both members", || {
        told(&rig, "claude-lead", "claude-1").min(told(&rig, "claude-lead", "claude-2")) > 0
    })
    .await;
    rig.stop().await.unwrap();

    assert!(first.contains(MEMBER_TOLD), "{first}");
    assert!(first.contains("with item 1.1 unfinished"), "{first}");
    assert!(
        first.contains(&format!("- claude-2 (member, task {}): waiting", tasks[2])),
        "{first}"
    );
    assert!(second.contains("with item 2.1 unfinished"), "{second}");
    assert!(
        second.contains(&format!("- claude-1 (member, task {}): waiting", tasks[1])),
        "{second}"
    );
    assert_eq!(told(&rig, "claude-1", MEMBER_TOLD), 1);
    assert_eq!(told(&rig, "claude-2", MEMBER_TOLD), 1);
}

// Rule: a member that waits for a member that failed is told that it failed.
#[tokio::test]
async fn a_member_that_waits_for_a_failed_member_is_told_it_failed() {
    let mut rig = crew("sleep", "fail").await;
    may_sleep_long(&rig);
    let (_, tasks) = started(&mut rig).await;
    rig.status_is(&tasks[2], TaskStatus::Failed).await;
    rig.status_is(&tasks[1], TaskStatus::Waiting).await;
    let_a_sleep_pass(&rig);

    let told_to_wait = message_to(&rig, "claude-1", MEMBER_TOLD).await;
    rig.stop().await.unwrap();

    assert!(told_to_wait.contains(MEMBER_TOLD), "{told_to_wait}");
    assert!(
        told_to_wait.contains(&format!("- claude-2 (member, task {}): failed", tasks[2])),
        "{told_to_wait}"
    );
}

// Rule: a member that is still stuck after its message is reported to its lead, and when that changes nothing to the
// human, once.
#[tokio::test]
async fn a_member_still_stuck_after_its_message_is_reported_to_the_lead_and_then_to_the_human_once() {
    let mut rig = crew("sleep", "work").await;
    let (_, tasks) = started(&mut rig).await;

    let notice = rig.notification_with("is stuck with item 1.1").await;
    looked_again(&rig).await;
    rig.stop().await.unwrap();

    assert!(notice.contains("Team "), "{notice}");
    assert!(notice.contains("claude-1 is stuck with item 1.1"), "{notice}");
    assert!(notice.contains(&format!("agent say {} ", tasks[0])), "{notice}");
    assert_eq!(told(&rig, "claude-1", MEMBER_TOLD), 1);
    assert_eq!(told(&rig, "claude-lead", &format!("claude-1{LEAD_TOLD}")), 1);
    let notices: Vec<_> = rig
        .notifications()
        .into_iter()
        .filter(|text| text.contains("is stuck with item"))
        .collect();
    assert_eq!(notices.len(), 1, "{notices:?}");
}

// Rule: a member that works after its message is not stuck any more: its count of steps is cleared.
#[tokio::test]
async fn a_member_that_works_after_its_message_starts_counting_again() {
    let mut rig = crew("sleep,work", "sleep").await;
    let (_, tasks) = started(&mut rig).await;

    rig.wait_for("the member was told", || told(&rig, "claude-1", MEMBER_TOLD) == 1)
        .await;
    rig.state_where("the member worked and its count is cleared", |state| {
        state.find_task(&tasks[1]).is_some_and(|found| {
            matches!(
                found.member.runs().last().map(agent_core::state::Run::state),
                Some(RunState::Ended {
                    end: RunEnd::Reported {
                        outcome: RunOutcome::Done
                    },
                    ..
                })
            )
        }) && state.escalations().stuck_wakes(&tasks[1]) == 0
    })
    .await;
    rig.stop().await.unwrap();

    assert_eq!(told(&rig, "claude-1", MEMBER_TOLD), 1);
}

// Rule: a member that sleeps while the investigation it asked for goes on is not stuck; the answer wakes it.
#[tokio::test]
async fn a_member_waiting_for_its_investigation_is_not_stuck() {
    let mut rig = Rig::new(
        &[
            normal("claude-lead", "hold"),
            normal("claude-1", "inv-add:How to solve this problem?,done"),
            investigator("inv-r1", "hold-done:Here is the late answer"),
            investigator("inv-r2", "hold-done:Here is the late answer"),
        ],
        1,
        true,
    )
    .await;
    patient(&rig);
    rig.wake_sleeping_teams();
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    std::fs::write(
        rig.home.config_file(),
        format!("{config}\n[investigations]\nanswer_minutes = 1440\n"),
    )
    .unwrap();
    rig.start().await;
    let (team, tasks) = rig
        .run(
            &["claude-lead", "claude-1"],
            ONE,
            MergeMode::Autopilot,
            Some("claude-lead"),
        )
        .await;
    rig.state_where("the member sleeps while its investigator works", |state| {
        state
            .find_task(&tasks[1])
            .is_some_and(|found| found.member.status() == TaskStatus::Waiting)
            && state.team(&team).is_some_and(|team| {
                team.reviewers()
                    .iter()
                    .any(|m| m.role() == Some(Role::Investigator) && m.status() == TaskStatus::Running)
            })
    })
    .await;

    let asked = rig.clock_of().now();
    rig.wait_for("ten minutes of the clock passed", || {
        rig.clock_of().now() > asked + time::Duration::minutes(10)
    })
    .await;
    looked_again(&rig).await;
    let stuck = rig.state().escalations().stuck_wakes(&tasks[1]);
    let messages = told(&rig, "claude-1", MEMBER_TOLD);
    let runs = rig.runs(&tasks[1]);
    rig.stop().await.unwrap();

    assert_eq!(messages, 0);
    assert_eq!(stuck, 0);
    assert_eq!(runs, 1, "woken while its investigation went on");
}

// Rule: the steps taken for a member are kept by the daemon across a restart: the step after it is the lead's.
#[tokio::test]
async fn the_stuck_count_survives_a_restart() {
    let mut rig = crew("sleep", "work").await;
    let (_, tasks) = started(&mut rig).await;
    rig.wait_for("the member was told", || told(&rig, "claude-1", MEMBER_TOLD) == 1)
        .await;
    rig.state_where("the member's first step is saved", |state| {
        state.escalations().stuck_wakes(&tasks[1]) == 1
    })
    .await;
    rig.stop().await.unwrap();
    assert_eq!(told(&rig, "claude-lead", &format!("claude-1{LEAD_TOLD}")), 0);

    rig.start().await;
    rig.wait_for("the lead was told of the member", || {
        told(&rig, "claude-lead", &format!("claude-1{LEAD_TOLD}")) == 1
    })
    .await;
    rig.stop().await.unwrap();

    assert_eq!(told(&rig, "claude-1", MEMBER_TOLD), 1);
}

/// What a member asks a worker for, as its fake CLI sends it to the bus: a request of the old form, with no plan to
/// check it against.
const DELEGATION: &str = r#"{"goal":"a look-up","workdir":"/tmp","steps":"ls","returns":"the list"}"#;

// Rule: a member that sleeps while the worker it asked for has not answered is not stuck; the answer wakes it.
#[tokio::test]
async fn a_member_waiting_for_its_delegation_is_not_stuck() {
    let mut rig = Rig::new(
        &[
            normal("claude-lead", "hold"),
            normal("claude-1", "ask-worker-unplanned:member"),
            investigator("inv-r1", "sleep"),
            investigator("inv-r2", "sleep"),
        ],
        1,
        true,
    )
    .await;
    patient(&rig);
    rig.wake_sleeping_teams();
    std::fs::create_dir(rig.home.root().join("fake-requests")).unwrap();
    std::fs::write(
        rig.home.root().join("fake-requests/member.jsonl"),
        format!("{DELEGATION}\n"),
    )
    .unwrap();
    rig.start().await;
    let (_, tasks) = rig
        .run(
            &["claude-lead", "claude-1"],
            ONE,
            MergeMode::Autopilot,
            Some("claude-lead"),
        )
        .await;
    rig.status_is(&tasks[1], TaskStatus::Waiting).await;
    rig.wait_for("the request of the member is answered", || {
        std::fs::read_to_string(rig.worktree(&tasks[1]).join(".fake-delegate-1")).is_ok_and(|answer| !answer.is_empty())
    })
    .await;
    let answer = std::fs::read_to_string(rig.worktree(&tasks[1]).join(".fake-delegate-1")).unwrap();
    assert!(
        answer.contains("\"isError\":false") || !answer.contains("isError"),
        "{answer}"
    );

    let asked = rig.clock_of().now();
    rig.wait_for("ten minutes of the clock passed", || {
        rig.clock_of().now() > asked + time::Duration::minutes(10)
    })
    .await;
    looked_again(&rig).await;
    let stuck = rig.state().escalations().stuck_wakes(&tasks[1]);
    let messages = told(&rig, "claude-1", MEMBER_TOLD);
    rig.stop().await.unwrap();

    assert_eq!(messages, 0);
    assert_eq!(stuck, 0);
}

// Rule: the human is told about a stuck member once, however many looks follow the notice.
#[tokio::test]
async fn the_human_is_told_about_a_stuck_member_once_while_looks_go_on() {
    let mut rig = crew("sleep", "work").await;
    started(&mut rig).await;
    rig.notification_with("is stuck with item 1.1").await;

    let told_at = rig.clock_of().now();
    rig.wait_for("an hour of the clock passed after the notice", || {
        rig.clock_of().now() > told_at + time::Duration::hours(1)
    })
    .await;
    looked_again(&rig).await;
    rig.stop().await.unwrap();

    let notices: Vec<_> = rig
        .notifications()
        .into_iter()
        .filter(|text| text.contains("is stuck with item"))
        .collect();
    assert_eq!(notices.len(), 1, "{notices:?}");
}

/// Says `text` to the agent of `task`, as `agent say` does: a message on the bus that wakes it.
async fn say(rig: &Rig, task: &TaskId, text: &str) {
    let reply = crate::client::Connection::connect(&rig.home.socket_file())
        .await
        .unwrap()
        .request(
            Client::Cli,
            Command::Say(agent_core::protocol::SayRequest {
                target: agent_core::protocol::Target::Task(task.clone()),
                text: text.to_owned().try_into().unwrap(),
            }),
        )
        .await
        .unwrap();
    assert!(matches!(reply, Reply::Applied { .. }), "{reply:?}");
}

/// Whether `task` waits in `state` after `runs` runs, the last of which ended with `outcome`.
fn ended_with(state: &agent_core::state::State, task: &TaskId, runs: usize, outcome: RunOutcome) -> bool {
    state.find_task(task).is_some_and(|found| {
        found.member.status() == TaskStatus::Waiting
            && found.member.runs().len() == runs
            && matches!(
                found.member.runs().last().map(agent_core::state::Run::state),
                Some(RunState::Ended {
                    end: RunEnd::Reported { outcome: ended },
                    ..
                }) if *ended == outcome
            )
    })
}

/// The notices to the human about a stuck member.
fn stuck_notices(rig: &Rig) -> Vec<String> {
    rig.notifications()
        .into_iter()
        .filter(|text| text.contains("is stuck with item"))
        .collect()
}

// Rule: a member whose own gate runs is not stuck, however long it sleeps: nobody wakes it, its lead is not told and the
// human is not told that the team sleeps.
#[tokio::test]
async fn a_member_whose_gate_runs_is_not_woken_nor_reported() {
    let mut rig = crew("gate-sleep", "work").await;
    may_sleep_long(&rig);
    let gate_marker = rig.home.root().join("gate-release");
    gate_waits_for(&rig, &gate_marker);
    let (_, tasks) = started(&mut rig).await;
    rig.state_where("the member slept with its item", |state| {
        ended_with(state, &tasks[1], 1, RunOutcome::Sleeping)
    })
    .await;
    let worktree = rig.worktree(&tasks[1]);
    rig.wait_for("the member asked for its gate", || {
        worktree.join(".fake-gate-asked-1").exists()
    })
    .await;
    let socket = rig.home.socket_file();
    let gate_task = tasks[1].clone();
    let gate_handle = tokio::spawn(async move {
        crate::client::Connection::connect(&socket)
            .await
            .unwrap()
            .request(Client::Cli, Command::Gate(GateRequest { task: gate_task }))
            .await
    });
    rig.wait_for("the gate to be accepted by the gate service", || {
        rig.home.gate_log(&tasks[1], std::num::NonZeroU32::MIN).is_file()
    })
    .await;
    // The time a member may sleep, while its gate runs.
    let_a_sleep_pass(&rig);
    looked_again(&rig).await;
    let stuck = rig.state().escalations().stuck_wakes(&tasks[1]);
    let member_told = told(&rig, "claude-1", MEMBER_TOLD);
    let lead_told = told(&rig, "claude-lead", &format!("claude-1{LEAD_TOLD}"));
    let notices = stuck_notices(&rig);
    let runs = rig.runs(&tasks[1]);

    std::fs::write(&gate_marker, "go\n").unwrap();
    let reply = gate_handle.await.unwrap().unwrap();
    assert!(matches!(reply, Reply::GateRecorded { .. }), "{reply:?}");
    rig.stop().await.unwrap();

    assert_eq!(member_told, 0);
    assert_eq!(lead_told, 0);
    assert_eq!(stuck, 0);
    assert_eq!(runs, 1, "woken while its gate ran");
    assert_eq!(notices, Vec::<String>::new());
}

// Rule: a member that reported DONE for its item has finished it while its lead has not taken it yet: woken by a message
// after that and asleep again, it is not woken, its lead is not told and the human is not notified.
#[tokio::test]
async fn a_member_that_reported_done_and_slept_after_a_message_is_not_stuck() {
    let mut rig = Rig::new(
        &[
            normal("claude-lead", "hold"),
            normal("claude-1", "work,sleep"),
            investigator("inv-r1", "sleep"),
            investigator("inv-r2", "sleep"),
        ],
        5,
        true,
    )
    .await;
    patient(&rig);
    rig.wake_sleeping_teams();
    rig.start().await;
    let (_, tasks) = rig
        .run(
            &["claude-lead", "claude-1"],
            ONE,
            MergeMode::Autopilot,
            Some("claude-lead"),
        )
        .await;
    rig.state_where("the member reported DONE", |state| {
        ended_with(state, &tasks[1], 1, RunOutcome::Done)
    })
    .await;
    say(&rig, &tasks[1], "Is item 1.1 finished?").await;
    rig.state_where("the member slept after the message", |state| {
        ended_with(state, &tasks[1], 2, RunOutcome::Sleeping)
    })
    .await;

    let slept = rig.clock_of().now();
    rig.wait_for("ten minutes of the clock passed", || {
        rig.clock_of().now() > slept + time::Duration::minutes(10)
    })
    .await;
    looked_again(&rig).await;
    let stuck = rig.state().escalations().stuck_wakes(&tasks[1]);
    let member_told = told(&rig, "claude-1", MEMBER_TOLD);
    let lead_told = told(&rig, "claude-lead", &format!("claude-1{LEAD_TOLD}"));
    let runs = rig.runs(&tasks[1]);
    rig.stop().await.unwrap();

    assert_eq!(member_told, 0);
    assert_eq!(lead_told, 0);
    assert_eq!(stuck, 0);
    assert_eq!(runs, 2, "woken after its DONE");
    assert_eq!(stuck_notices(&rig), Vec::<String>::new());
}

// Rule: a member whose DONE its lead sent back with `RETURNED:` is asked something new: when it sleeps after that, it is
// taken for stuck as before.
#[tokio::test]
async fn a_member_that_slept_after_its_work_was_returned_is_still_stuck() {
    let mut rig = Rig::new(
        &[
            normal("claude-lead", "sleep,return:claude-1:add the tests too,hold"),
            normal("claude-1", "work,sleep"),
            investigator("inv-r1", "sleep"),
            investigator("inv-r2", "sleep"),
        ],
        5,
        true,
    )
    .await;
    patient(&rig);
    rig.wake_sleeping_teams();
    rig.start().await;
    let (team, _) = rig
        .run(
            &["claude-lead", "claude-1"],
            ONE,
            MergeMode::Autopilot,
            Some("claude-lead"),
        )
        .await;

    let told_to_go_on = message_to(&rig, "claude-1", MEMBER_TOLD).await;
    let state = rig.state();
    rig.stop().await.unwrap();

    assert!(told_to_go_on.contains("with item 1.1 unfinished"), "{told_to_go_on}");
    let returns = state
        .team(&team)
        .unwrap()
        .item("1.1".parse().unwrap())
        .unwrap()
        .rejections()
        .map(<[_]>::len);
    assert_eq!(returns, Some(1));
}

// Rule: a non-empty completed plan means the member has finished its work even when it reports SLEEPING.
#[tokio::test]
async fn a_member_with_a_completed_plan_is_not_reported_as_stuck() {
    let mut rig = crew("plan-sleep:complete", "work").await;
    may_sleep_long(&rig);
    let plans = rig.home.root().join("fake-plans");
    std::fs::create_dir_all(&plans).unwrap();
    std::fs::write(
        plans.join("complete.md"),
        "Finish the assigned item.\n\n1. Implement\n[x] 1.1 Finish the work\n    Check: reviewer\n[x] 1.2 Verify the work\n    Check: reviewer\n",
    )
    .unwrap();
    let (_, tasks) = started(&mut rig).await;
    rig.state_where("the member slept with its completed plan", |state| {
        ended_with(state, &tasks[1], 1, RunOutcome::Sleeping)
    })
    .await;

    let_a_sleep_pass(&rig);
    looked_again(&rig).await;
    let wakes = rig.state().escalations().stuck_wakes(&tasks[1]);
    rig.stop().await.unwrap();

    assert_eq!(wakes, 0);
    assert_eq!(told(&rig, "claude-1", MEMBER_TOLD), 0);
    assert_eq!(stuck_notices(&rig), Vec::<String>::new());
    let logs = agent_runtime::history::Reader::open(&rig.home.history_file())
        .unwrap()
        .daemon_logs()
        .unwrap();
    assert!(!logs.iter().any(|entry| {
        entry.task() == Some(&tasks[1])
            && entry.fields().get("outcome").and_then(serde_json::Value::as_str) == Some("member_stuck")
    }));
}

// Rule: a later SLEEPING run with the same unfinished item does not repeat the human's notice.
#[tokio::test]
async fn a_member_with_an_unfinished_plan_is_announced_once_across_sleeping_runs() {
    let mut rig = crew("plan-sleep:unfinished", "work").await;
    let plans = rig.home.root().join("fake-plans");
    std::fs::create_dir_all(&plans).unwrap();
    std::fs::write(
        plans.join("unfinished.md"),
        "Finish the assigned item.\n\n1. Implement\n[x] 1.1 Finish the work\n    Check: reviewer\n[ ] 1.2 Verify the work\n    Check: reviewer\n",
    )
    .unwrap();
    let (_, tasks) = started(&mut rig).await;
    rig.notification_with("claude-1 is stuck with item 1.1").await;
    let runs = rig.runs(&tasks[1]);
    let next_run = usize::try_from(runs + 1).unwrap();
    say(&rig, &tasks[1], "Please continue item 1.1.").await;
    rig.state_where("the member slept again with its unfinished plan", |state| {
        ended_with(state, &tasks[1], next_run, RunOutcome::Sleeping)
    })
    .await;

    let_a_sleep_pass(&rig);
    looked_again(&rig).await;
    rig.stop().await.unwrap();

    assert!(runs >= 2, "the stuck-member wake already ran");
    assert_eq!(rig.runs(&tasks[1]), runs + 1);
    assert_eq!(stuck_notices(&rig).len(), 1);
}

/// Writes the all-done plan `complete` that the fake CLI copies with `plan-sleep:complete` or `plan-done:complete`.
fn complete_plan(rig: &Rig) {
    let plans = rig.home.root().join("fake-plans");
    std::fs::create_dir_all(&plans).unwrap();
    std::fs::write(
        plans.join("complete.md"),
        "Finish the assigned item.\n\n1. Implement\n[x] 1.1 Finish the work\n    Check: reviewer\n[x] 1.2 Verify the work\n    Check: reviewer\n",
    )
    .unwrap();
}

/// Whether the last run of `task` in `state` is its `runs`-th and ended with `outcome`, whatever its status now.
fn last_ended(state: &agent_core::state::State, task: &TaskId, runs: usize, outcome: RunOutcome) -> bool {
    state.find_task(task).is_some_and(|found| {
        found.member.runs().len() == runs
            && matches!(
                found.member.runs().last().map(agent_core::state::Run::state),
                Some(RunState::Ended {
                    end: RunEnd::Reported { outcome: ended },
                    ..
                }) if *ended == outcome
            )
    })
}

// Rule: a member woken as stuck that then finishes its plan and ends DONE starts counting again from zero.
#[tokio::test]
async fn a_woken_member_that_finishes_its_plan_and_ends_done_starts_counting_again() {
    let mut rig = crew("sleep,plan-done:complete", "work").await;
    complete_plan(&rig);
    let (_, tasks) = started(&mut rig).await;
    rig.wait_for("the member was told", || told(&rig, "claude-1", MEMBER_TOLD) == 1)
        .await;
    rig.state_where("the woken member finished its plan and ended DONE", |state| {
        last_ended(state, &tasks[1], 2, RunOutcome::Done)
    })
    .await;

    looked_again(&rig).await;
    let wakes = rig.state().escalations().stuck_wakes(&tasks[1]);
    rig.stop().await.unwrap();

    assert_eq!(wakes, 0);
}

// Rule: a member woken as stuck that then finishes its plan and sleeps starts counting again from zero.
#[tokio::test]
async fn a_woken_member_that_finishes_its_plan_and_sleeps_starts_counting_again() {
    let mut rig = crew("sleep,plan-sleep:complete", "work").await;
    complete_plan(&rig);
    let (_, tasks) = started(&mut rig).await;
    rig.wait_for("the member was told", || told(&rig, "claude-1", MEMBER_TOLD) == 1)
        .await;
    rig.state_where("the woken member finished its plan and slept", |state| {
        last_ended(state, &tasks[1], 2, RunOutcome::Sleeping)
    })
    .await;

    looked_again(&rig).await;
    let wakes = rig.state().escalations().stuck_wakes(&tasks[1]);
    rig.stop().await.unwrap();

    assert_eq!(wakes, 0);
}
