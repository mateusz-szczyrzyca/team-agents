//! Tests for `agent add`: an agent joins the team of an open round, as a new member with its own task.

use agent_core::log::{LogEvent, LogLevel};
use agent_core::protocol::{AddRequest, Client, Command, FailureKind, Reply, SwapRequest};
use agent_core::state::{MergeMode, State};
use agent_core::status::TaskStatus;
use agent_runtime::history::Reader;

use super::rig::{ONE, PARALLEL, Rig, investigator, normal};
use crate::client::{ClientError, Connection};

/// A reviewer that approves.
const APPROVE_SCENARIO: &str = "verify:VERDICT: APPROVE\\nSUMMARY: fine";

/// Sends `command` as the CLI does and returns the reply.
async fn ask(rig: &Rig, command: Command) -> Result<Reply, ClientError> {
    Connection::connect(&rig.home.socket_file())
        .await
        .unwrap()
        .request(Client::Cli, command)
        .await
}

/// The failure of a refused request.
fn refusal(result: Result<Reply, ClientError>) -> (FailureKind, String) {
    match result {
        Err(ClientError::Refused(failure)) => (failure.kind, failure.message),
        other => panic!("expected refused request, got {other:?}"),
    }
}

/// The open round of the first team of `state`.
fn round_of(state: &State) -> agent_core::ids::RoundId {
    state.teams()[0].rounds()[0].id().clone()
}

// Rule: an agent added to a running team takes the next ready item: its task is in the state with its own worktree on
// its own branch, the team is told on the bus, and the item goes to it at once.
#[tokio::test]
async fn an_added_member_takes_the_next_ready_item() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work"),
            normal("glm-1", "work"),
            normal("claude-9", "work"),
            investigator("inv-r1", APPROVE_SCENARIO),
            investigator("inv-r2", APPROVE_SCENARIO),
        ],
        5,
        true,
    )
    .await;
    rig.start().await;
    let (team, tasks) = rig
        .run(&["claude-1", "glm-1"], PARALLEL, MergeMode::Autopilot, Some("claude-1"))
        .await;
    let state = rig.state();
    let round = round_of(&state);

    let reply = ask(
        &rig,
        Command::Add(AddRequest {
            round: round.clone(),
            agent: "claude-9".parse().unwrap(),
        }),
    )
    .await
    .unwrap();

    let Reply::Added {
        team: added_team,
        task,
        became_coordinator,
        ..
    } = reply
    else {
        panic!("the agent was expected to be added: {reply:?}")
    };
    assert_eq!(added_team, team);
    assert!(
        !became_coordinator,
        "a team takes a member, it does not change its coordinator"
    );
    let state = rig
        .state_where("the added agent holds its task", |state| {
            state
                .find_task(&task)
                .is_some_and(|found| found.member.status() == TaskStatus::Running)
        })
        .await;
    assert_eq!(state.find_task(&task).unwrap().member.agent().name(), "claude-9");
    assert!(
        rig.worktree(&task).join(".git").exists(),
        "the new task has its own worktree"
    );
    let messages = bus_messages(&rig);
    rig.stop().await.unwrap();
    assert!(
        messages.iter().any(|message| message["kind"] == "member_added"),
        "the team is told: {messages:?}"
    );
    assert!(
        messages
            .iter()
            .any(|message| message["text"].as_str().is_some_and(|text| text.contains(task.as_str()))),
        "the message names the task: {messages:?}"
    );
    assert!(tasks.iter().all(|other| other != &task), "the task is new");
}

// Rule: with no ready item, the added agent waits without a run.
#[tokio::test]
async fn an_added_member_waits_without_a_run_when_no_item_is_ready() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work"),
            normal("glm-1", "work"),
            normal("claude-9", "work"),
            investigator("inv-r1", APPROVE_SCENARIO),
            investigator("inv-r2", APPROVE_SCENARIO),
        ],
        5,
        true,
    )
    .await;
    rig.start().await;
    rig.run(&["claude-1", "glm-1"], ONE, MergeMode::Autopilot, Some("claude-1"))
        .await;
    // The only item is taken by the coordinator: nothing is ready for the new member.
    let round = round_of(&rig.state());

    let reply = ask(
        &rig,
        Command::Add(AddRequest {
            round,
            agent: "claude-9".parse().unwrap(),
        }),
    )
    .await
    .unwrap();
    let Reply::Added { task, .. } = reply else {
        panic!("the agent was expected to be added: {reply:?}")
    };
    let state = rig.state();
    rig.stop().await.unwrap();

    let member = state.find_task(&task).unwrap().member;
    assert_eq!(
        member.status(),
        TaskStatus::Waiting,
        "it waits for an item with no run until one is assigned"
    );
    assert_eq!(member.runs().len(), 0, "it has no run before an item is ready");
}

// Rule: each refusal of D3 is answered with its line, and the first refusal that applies is the one given.
#[tokio::test]
async fn every_refusal_is_answered_with_its_line_in_order() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work"),
            normal("glm-1", "work"),
            investigator("inv-r1", APPROVE_SCENARIO),
            investigator("inv-r2", APPROVE_SCENARIO),
        ],
        5,
        true,
    )
    .await;
    rig.start().await;
    rig.run(&["claude-1"], ONE, MergeMode::Autopilot, Some("claude-1"))
        .await;
    let round = round_of(&rig.state());

    let unknown_round = refusal(
        ask(
            &rig,
            Command::Add(AddRequest {
                round: "round-20261120-144101-r7q2".parse().unwrap(),
                agent: "glm-1".parse().unwrap(),
            }),
        )
        .await,
    );
    assert_eq!(unknown_round.1, "unknown round round-20261120-144101-r7q2");

    let unknown_agent = refusal(
        ask(
            &rig,
            Command::Add(AddRequest {
                round: round.clone(),
                agent: "nobody-1".parse().unwrap(),
            }),
        )
        .await,
    );
    assert_eq!(unknown_agent.0, FailureKind::Invalid);
    assert_eq!(unknown_agent.1, "unknown agent nobody-1: it is not in agents.toml");

    let in_team = refusal(
        ask(
            &rig,
            Command::Add(AddRequest {
                round,
                agent: "claude-1".parse().unwrap(),
            }),
        )
        .await,
    );
    assert_eq!(in_team.0, FailureKind::Conflict);
    assert!(in_team.1.starts_with("claude-1 is already in"), "{}", in_team.1);
    rig.stop().await.unwrap();
}

// Rule: a swap refused for an agent in a run stays refused: the run check moved to `running_task_of` and is shared.
#[tokio::test]
async fn a_swap_is_refused_as_before_for_an_agent_in_a_run() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "hold"),
            normal("glm-1", "work"),
            investigator("inv-r1", APPROVE_SCENARIO),
            investigator("inv-r2", APPROVE_SCENARIO),
        ],
        5,
        true,
    )
    .await;
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.prompt(&tasks[0], 1).await;

    let (kind, _) = refusal(
        ask(
            &rig,
            Command::Swap(SwapRequest {
                task: tasks[0].clone(),
                agent: "claude-1".parse().unwrap(),
            }),
        )
        .await,
    );
    rig.stop().await.unwrap();
    assert_eq!(kind, FailureKind::Conflict);
}

// Rule: an added member is a `team_changed` log row with `change=member_added`, and its decision is a
// `decision_taken` row that names the member's task and the round.
#[tokio::test]
async fn the_log_and_the_decision_name_the_added_member() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work"),
            normal("glm-1", "work"),
            normal("claude-9", "work"),
            investigator("inv-r1", APPROVE_SCENARIO),
            investigator("inv-r2", APPROVE_SCENARIO),
        ],
        5,
        true,
    )
    .await;
    configure(&rig, "\n[log]\nlevel = \"debug\"\n");
    rig.start().await;
    rig.run(&["claude-1", "glm-1"], PARALLEL, MergeMode::Autopilot, Some("claude-1"))
        .await;
    let state = rig.state();
    let round = round_of(&state);
    let reply = ask(
        &rig,
        Command::Add(AddRequest {
            round: round.clone(),
            agent: "claude-9".parse().unwrap(),
        }),
    )
    .await
    .unwrap();
    let Reply::Added { task, .. } = reply else {
        panic!("the agent was expected to be added: {reply:?}")
    };
    rig.stop().await.unwrap();

    let reader = Reader::open(&rig.home.history_file()).unwrap();
    let logs = reader.daemon_logs().unwrap();
    let changed = logs
        .iter()
        .find(|row| {
            row.event() == LogEvent::TeamChanged
                && row.fields().get("change").and_then(|v| v.as_str()) == Some("member_added")
        })
        .expect("expected a team_changed row with change member_added");
    assert_eq!(changed.level(), LogLevel::Info);
    assert_eq!(changed.task(), Some(&task));
    assert_eq!(changed.rounds(), std::slice::from_ref(&round));
    let decision = logs
        .iter()
        .find(|row| {
            row.event() == LogEvent::DecisionTaken
                && row.fields().get("decision").and_then(|v| v.as_str()) == Some("member_added")
        })
        .expect("expected a decision_taken row with decision member_added");
    assert_eq!(decision.level(), LogLevel::Debug);
    assert!(decision.fields().get("input").is_some(), "{decision:?}");
    assert!(decision.fields()["result"].to_string().contains(task.as_str()));
}

/// Adds `table` to the configuration of `rig`, before the daemon starts.
fn configure(rig: &Rig, table: &str) {
    let mut config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    config.push_str(table);
    std::fs::write(rig.home.config_file(), config).unwrap();
}

/// The messages the bus of `rig` has written, one JSON object per line of `messages.jsonl`. A missing file means no
/// message yet; any other I/O error fails the test rather than hiding a message.
fn bus_messages(rig: &Rig) -> Vec<serde_json::Value> {
    let path = rig.home.root().join("bus/messages.jsonl");
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(error) => panic!("cannot read the bus messages {}: {error}", path.display()),
    };
    text.lines()
        .map(|line| serde_json::from_str(line).expect("a bus message is one JSON object per line"))
        .collect()
}
