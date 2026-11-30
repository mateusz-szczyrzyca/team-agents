//! Tests for `agent add`: an agent joins the team of an open round, as a new member with its own task.

use std::str::FromStr;

use agent_core::config::{AbsolutePath, Program};
use agent_core::ids::{AgentName, TaskId};
use agent_core::log::{LogEvent, LogLevel};
use agent_core::protocol::{AddRequest, Client, Command, FailureKind, Reply, SwapRequest};
use agent_core::state::{ItemPhase, MergeMode, State};
use agent_core::status::TaskStatus;
use agent_runtime::agentbus::{AgentBus, BusTier, MemberState, NewMember};
use agent_runtime::history::Reader;

use super::rig::{ONE, PARALLEL, Rig, git, investigator, normal};
use crate::client::{ClientError, Connection};
use crate::daemon::team::task_branch;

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
        messages.iter().any(|message| message["text"]
            .as_str()
            .is_some_and(|text| text.contains(task.as_str()))),
        "the message names the task: {messages:?}"
    );
    assert!(tasks.iter().all(|other| other != &task), "the task is new");
}

/// Three items. The coordinator takes no item, so the member takes 1.1 and the next ready item is 2.1.
const THREE: &str = "\
Build the things.

1. First
[ ] 1.1 One
    Do one.

2. Second
[ ] 2.1 Two
    Do two.

3. Third
[ ] 3.1 Three
    Do three.
";

// Rule: the added member takes the next ready item at once, on its own branch in its own worktree, and the team is
// told once with the text of the member_added message; the item after it stays pending.
#[tokio::test]
async fn the_added_member_takes_the_ready_item_with_exact_branch_worktree_and_message() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "hold"),
            normal("glm-1", "hold"),
            normal("claude-9", "hold"),
            investigator("inv-r1", APPROVE_SCENARIO),
            investigator("inv-r2", APPROVE_SCENARIO),
        ],
        5,
        true,
    )
    .await;
    rig.start().await;
    rig.run(&["claude-1", "glm-1"], THREE, MergeMode::Autopilot, Some("claude-1"))
        .await;
    let round = round_of(&rig.state());
    let agent: AgentName = "claude-9".parse().unwrap();

    let reply = ask(
        &rig,
        Command::Add(AddRequest {
            round,
            agent: agent.clone(),
        }),
    )
    .await
    .unwrap();
    let Reply::Added { task, .. } = reply else {
        panic!("the agent was expected to be added: {reply:?}")
    };
    let branch = task_branch(&agent, &task).unwrap();
    // An item's branch is the task's branch with the item's number at its end.
    let item_branch = format!("{branch}-2.1");
    rig.item_where("2.1", "the added member is assigned the next ready item", |phase| {
        matches!(phase, ItemPhase::InProgress { assignee, branch: on } if *assignee == agent && on.to_string() == item_branch)
    })
    .await;
    let checked_out = git(&rig.worktree(&task), &["rev-parse", "--abbrev-ref", "HEAD"]);
    let messages = bus_messages(&rig);
    rig.stop().await.unwrap();

    assert_eq!(
        checked_out.trim(),
        item_branch,
        "the worktree is on the branch of the item it was given"
    );
    let receipts: Vec<&serde_json::Value> = messages
        .iter()
        .filter(|message| message["kind"] == "member_added")
        .collect();
    assert_eq!(receipts.len(), 1, "the team is told once: {messages:?}");
    assert_eq!(
        receipts[0]["text"],
        format!("claude-9 joined the team as {task} (normal): the harness gives it the next item that is ready."),
    );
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

// Rule: the refusals of `agent add` that two running teams can reach are answered with their exact lines, and the
// first refusal that applies is the one given: an unknown round comes before an unknown agent.
#[tokio::test]
async fn refusals_of_add_are_answered_with_their_exact_lines() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "hold"),
            normal("glm-1", "hold"),
            investigator("inv-r1", APPROVE_SCENARIO),
            investigator("inv-r2", APPROVE_SCENARIO),
        ],
        5,
        true,
    )
    .await;
    rig.start().await;
    let (team_a, tasks_a) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.prompt(&tasks_a[0], 1).await;
    let (team_b, tasks_b) = rig.run(&["glm-1"], ONE, MergeMode::Autopilot, None).await;
    rig.prompt(&tasks_b[0], 1).await;
    let state = rig.state();
    let round_b = state.team(&team_b).unwrap().rounds()[0].id().clone();

    let cases = [
        (
            "round-20261120-144101-r7q2",
            "glm-1",
            "unknown round round-20261120-144101-r7q2".to_owned(),
        ),
        (
            round_b.as_str(),
            "nobody-1",
            "unknown agent nobody-1: it is not in agents.toml".to_owned(),
        ),
        (
            round_b.as_str(),
            "glm-1",
            format!("glm-1 is already in {team_b} as {}", tasks_b[0]),
        ),
        (
            round_b.as_str(),
            "claude-1",
            format!("claude-1 holds {} in {team_a}: add it when that team ends", tasks_a[0]),
        ),
        (
            "round-20261120-144101-r7q2",
            "nobody-1",
            "unknown round round-20261120-144101-r7q2".to_owned(),
        ),
    ];
    let mut answers = Vec::new();
    for (round, agent, _) in &cases {
        let (_, message) = refusal(
            ask(
                &rig,
                Command::Add(AddRequest {
                    round: round.parse().unwrap(),
                    agent: agent.parse().unwrap(),
                }),
            )
            .await,
        );
        answers.push(message);
    }
    rig.stop().await.unwrap();

    for ((_, _, expected), answer) in cases.iter().zip(&answers) {
        assert_eq!(answer, expected);
    }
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

// Rule: a swap of another team's task to an agent that runs now is refused with the line of the run; the run check that
// `agent add` shares with swap gives the same answer as before it was moved.
#[tokio::test]
async fn a_swap_to_an_agent_in_a_run_of_another_team_is_refused_with_its_line() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "hold"),
            normal("glm-1", "hold"),
            investigator("inv-r1", APPROVE_SCENARIO),
            investigator("inv-r2", APPROVE_SCENARIO),
        ],
        5,
        true,
    )
    .await;
    rig.start().await;
    let (_, tasks_a) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.prompt(&tasks_a[0], 1).await;
    let (_, tasks_b) = rig.run(&["glm-1"], ONE, MergeMode::Autopilot, None).await;
    rig.prompt(&tasks_b[0], 1).await;

    let (kind, message) = refusal(
        ask(
            &rig,
            Command::Swap(SwapRequest {
                task: tasks_b[0].clone(),
                agent: "claude-1".parse().unwrap(),
            }),
        )
        .await,
    );
    rig.stop().await.unwrap();
    assert_eq!(kind, FailureKind::Conflict);
    assert_eq!(
        message,
        format!("claude-1 runs {} now; swap when it is free", tasks_a[0])
    );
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

// Rule: a member the bus refuses leaves the crew, the worktrees and the branches as they were. The bus already knows the
// agent in the team (added to the bus only), so `team-add` answers that it is a member and the daemon reports it.
#[tokio::test]
async fn a_bus_refusal_leaves_the_crew_the_worktree_and_the_branch_as_before() {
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
    let (team, _) = rig
        .run(&["claude-1", "glm-1"], PARALLEL, MergeMode::Autopilot, Some("claude-1"))
        .await;
    let round = round_of(&rig.state());
    let agent: AgentName = "claude-9".parse().unwrap();
    let invented = TaskId::from_str("task-20261120-144101-w3xk").unwrap();
    let bus = AgentBus::new(
        Program::from_str(crate::daemon::owner::fixture::agentbus_binary().to_str().unwrap()).unwrap(),
        AbsolutePath::from_str(rig.home.root().to_str().unwrap()).unwrap(),
    );
    bus.team_add(
        &team,
        &agent,
        &NewMember {
            task: invented.clone(),
            branch: task_branch(&agent, &invented).unwrap(),
            worktree: AbsolutePath::from_str(rig.home.root().join("bus-only").to_str().unwrap()).unwrap(),
            tier: BusTier::Normal,
            state: MemberState::Active,
            provider: Some("claude".to_owned()),
        },
    )
    .await
    .unwrap();
    let crew_before = crew_of(&rig.state());
    let worktrees_before = worktrees_of(&rig.repo);
    let branches_before = git(&rig.repo, &["branch", "--list"]);

    let (kind, message) = refusal(
        ask(
            &rig,
            Command::Add(AddRequest {
                round,
                agent: agent.clone(),
            }),
        )
        .await,
    );
    let crew_after = crew_of(&rig.state());
    let worktrees_after = worktrees_of(&rig.repo);
    let branches_after = git(&rig.repo, &["branch", "--list"]);
    rig.stop().await.unwrap();

    assert_eq!(kind, FailureKind::Internal);
    assert!(
        message.starts_with(&format!("the bus did not add claude-9 to {team}")),
        "{message}"
    );
    assert_eq!(crew_after, crew_before, "the crew is as it was");
    assert_eq!(
        worktrees_after, worktrees_before,
        "no worktree is left for the refused member"
    );
    assert_eq!(
        branches_after, branches_before,
        "no branch is left for the refused member"
    );
}

/// The task and the agent of every member of every team of `state`, in state order: what the crew is, without the
/// statuses that the running team changes.
fn crew_of(state: &State) -> Vec<(String, String)> {
    state
        .teams()
        .iter()
        .flat_map(|team| {
            team.crew()
                .roster()
                .into_iter()
                .map(|(_, member)| (member.task().to_string(), member.agent().name().to_owned()))
                .collect::<Vec<_>>()
        })
        .collect()
}

/// The paths and the branches of the worktrees of `repo`, from the porcelain listing: the commit of each worktree moves
/// while its team works, so the commits are left out.
fn worktrees_of(repo: &std::path::Path) -> Vec<String> {
    git(repo, &["worktree", "list", "--porcelain"])
        .lines()
        .filter(|line| line.starts_with("worktree ") || line.starts_with("branch "))
        .map(str::to_owned)
        .collect()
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
