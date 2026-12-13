//! Tests for `agent add`: an agent joins the team of an open round, as a new member with its own task.

use std::str::FromStr;

use agent_core::config::{AbsolutePath, Program};
use agent_core::ids::{AgentName, TaskId};
use agent_core::log::{LogEvent, LogLevel};
use agent_core::protocol::{AddRequest, Client, Command, FailureKind, Reply, SwapRequest};
use agent_core::protocol::{ControlRequest, Target};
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
    // `hold` keeps the run, and so the round, open until the last request: with `work` the round could be reviewed,
    // merged and closed first under load, and the earlier refusal "is closed" was given instead (#648).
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
    let (_team, tasks) = rig
        .run(&["claude-1"], ONE, MergeMode::Autopilot, Some("claude-1"))
        .await;
    rig.status_is(&tasks[0], TaskStatus::Running).await;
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

// Rule: a closed round refuses `agent add` with its line, before the agent is checked: an unknown agent gets the same
// line as a known one.
#[tokio::test]
async fn a_closed_round_is_refused_with_its_line_before_the_agent_is_checked() {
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
    let (team, _) = rig
        .run(&["claude-1"], ONE, MergeMode::Autopilot, Some("claude-1"))
        .await;
    let state = rig
        .state_where("the round of claude-1 to be closed", |state| {
            state
                .team(&team)
                .is_some_and(|team| team.rounds().iter().all(|round| !round.is_open()))
        })
        .await;
    let round = round_of(&state);

    let mut answers = Vec::new();
    for agent in ["nobody-1", "glm-1"] {
        answers.push(refusal(
            ask(
                &rig,
                Command::Add(AddRequest {
                    round: round.clone(),
                    agent: agent.parse().unwrap(),
                }),
            )
            .await,
        ));
    }
    rig.stop().await.unwrap();

    for (kind, message) in answers {
        assert_eq!(kind, FailureKind::Conflict);
        assert_eq!(message, format!("{round} is closed: add an agent to an open round"));
    }
}

// Rule: a team a human stopped is refused as a closed round: the stop abandons the round before the agent is checked, so
// the round line comes first. The line of a stopped team is not reached through a stop, since the stop closes the round.
#[tokio::test]
async fn a_stopped_team_is_refused_as_its_closed_round() {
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
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.status_is(&tasks[0], TaskStatus::Running).await;
    let reply = ask(
        &rig,
        Command::Stop(ControlRequest {
            target: Target::Team(team.clone()),
        }),
    )
    .await
    .unwrap();
    assert!(matches!(reply, Reply::Applied { .. }), "{reply:?}");
    rig.status_is(&tasks[0], TaskStatus::Stopped).await;
    let round = round_of(&rig.state());

    let answer = refusal(
        ask(
            &rig,
            Command::Add(AddRequest {
                round: round.clone(),
                agent: "glm-1".parse().unwrap(),
            }),
        )
        .await,
    );
    rig.stop().await.unwrap();
    assert_eq!(
        answer,
        (
            FailureKind::Conflict,
            format!("{round} is closed: add an agent to an open round")
        )
    );
}

// Rule: a paused team refuses `agent add` with its line.
#[tokio::test]
async fn a_paused_team_is_refused_with_its_line() {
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
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.status_is(&tasks[0], TaskStatus::Running).await;
    let reply = ask(
        &rig,
        Command::Pause(ControlRequest {
            target: Target::Team(team.clone()),
        }),
    )
    .await
    .unwrap();
    assert!(matches!(reply, Reply::Applied { .. }), "{reply:?}");
    rig.status_is(&tasks[0], TaskStatus::Paused).await;
    let round = round_of(&rig.state());

    let answer = refusal(
        ask(
            &rig,
            Command::Add(AddRequest {
                round,
                agent: "glm-1".parse().unwrap(),
            }),
        )
        .await,
    );
    rig.stop().await.unwrap();
    assert_eq!(
        answer,
        (FailureKind::Conflict, format!("{team} is paused: unpause it first"))
    );
}

// Rule: a worker of `[tiers] workers` is refused with its line: workers serve every team through `delegate`.
#[tokio::test]
async fn a_worker_is_refused_with_its_line() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "hold"),
            normal("worker-1", "work"),
            investigator("inv-r1", APPROVE_SCENARIO),
            investigator("inv-r2", APPROVE_SCENARIO),
        ],
        5,
        true,
    )
    .await;
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    let text = config.replace(
        "normal = [\"claude-1\", \"worker-1\"]",
        "normal = [\"claude-1\"]\nworkers = [\"worker-1\"]",
    );
    assert_ne!(text, config, "the worker is listed in the configuration");
    std::fs::write(rig.home.config_file(), text).unwrap();
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.status_is(&tasks[0], TaskStatus::Running).await;
    let round = round_of(&rig.state());

    let answer = refusal(
        ask(
            &rig,
            Command::Add(AddRequest {
                round,
                agent: "worker-1".parse().unwrap(),
            }),
        )
        .await,
    );
    rig.stop().await.unwrap();
    assert_eq!(
        answer,
        (
            FailureKind::Invalid,
            "worker-1 is a worker of [tiers] workers: workers serve every team through delegate".to_owned()
        )
    );
}

// Rule: the kinds of the refusals that two running teams reach are the kinds of their lines: a missing round is not
// found, an unknown or worker agent is invalid, and a conflict with a team is a conflict.
#[tokio::test]
async fn refusals_of_add_carry_their_kinds() {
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
    rig.status_is(&tasks_a[0], TaskStatus::Running).await;
    let (team_b, tasks_b) = rig.run(&["glm-1"], ONE, MergeMode::Autopilot, None).await;
    rig.status_is(&tasks_b[0], TaskStatus::Running).await;
    let state = rig.state();
    let round_b = state.team(&team_b).unwrap().rounds()[0].id().clone();

    let cases = [
        (
            "round-20261120-144101-r7q2",
            "glm-1",
            FailureKind::NotFound,
            "unknown round round-20261120-144101-r7q2".to_owned(),
        ),
        (
            round_b.as_str(),
            "nobody-1",
            FailureKind::Invalid,
            "unknown agent nobody-1: it is not in agents.toml".to_owned(),
        ),
        (
            round_b.as_str(),
            "glm-1",
            FailureKind::Conflict,
            format!("glm-1 is already in {team_b} as {}", tasks_b[0]),
        ),
        (
            round_b.as_str(),
            "claude-1",
            FailureKind::Conflict,
            format!("claude-1 holds {} in {team_a}: add it when that team ends", tasks_a[0]),
        ),
    ];
    let mut answers = Vec::new();
    for (round, agent, _, _) in &cases {
        answers.push(refusal(
            ask(
                &rig,
                Command::Add(AddRequest {
                    round: round.parse().unwrap(),
                    agent: agent.parse().unwrap(),
                }),
            )
            .await,
        ));
    }
    rig.stop().await.unwrap();

    for ((_, _, kind, message), answer) in cases.into_iter().zip(answers) {
        assert_eq!(answer, (kind, message));
    }
}

// Rule: a refused add that the bus turns down changes no record of the crews, and logs no member_added decision or
// team change; the crews are compared as typed values, not as their text.
#[tokio::test]
async fn a_refused_add_keeps_every_crew_record_and_logs_no_member_added() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "hold"),
            normal("glm-1", "hold"),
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
    let (team, tasks) = rig
        .run(&["claude-1", "glm-1"], PARALLEL, MergeMode::Autopilot, Some("claude-1"))
        .await;
    rig.status_is(&tasks[0], TaskStatus::Running).await;
    rig.status_is(&tasks[1], TaskStatus::Running).await;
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
            worktree: AbsolutePath::from_str(rig.home.root().join("bus-only-2").to_str().unwrap()).unwrap(),
            tier: BusTier::Normal,
            state: MemberState::Active,
            provider: Some("claude".to_owned()),
        },
    )
    .await
    .unwrap();
    let crews_before: Vec<_> = rig.state().teams().iter().map(|team| team.crew().clone()).collect();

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
    let crews_after: Vec<_> = rig.state().teams().iter().map(|team| team.crew().clone()).collect();
    rig.stop().await.unwrap();

    assert_eq!(kind, FailureKind::Internal);
    assert!(
        message.starts_with(&format!("the bus did not add claude-9 to {team}")),
        "{message}"
    );
    assert_eq!(crews_after, crews_before, "every crew record is as it was");

    let reader = Reader::open(&rig.home.history_file()).unwrap();
    let logs = reader.daemon_logs().unwrap();
    assert!(
        !logs.iter().any(|row| {
            (row.event() == LogEvent::TeamChanged
                && row.fields().get("change").and_then(|v| v.as_str()) == Some("member_added"))
                || (row.event() == LogEvent::DecisionTaken
                    && row.fields().get("decision").and_then(|v| v.as_str()) == Some("member_added"))
        }),
        "a refused add logs no member_added"
    );
}

// Rule: an investigator that reviews a pull request of another team is refused with the line of its run: a reviewer is
// not in the crew, so the other-team check does not catch it, and the run check does.
#[tokio::test]
async fn an_investigator_in_a_review_run_is_refused_with_its_line() {
    let mut rig = Rig::new(
        &[
            normal("claude-2", "work"),
            normal("glm-1", "hold"),
            investigator("inv-r1", "hold"),
            investigator("inv-r2", APPROVE_SCENARIO),
        ],
        5,
        true,
    )
    .await;
    rig.start().await;
    let (review_team, _) = rig
        .run(&["claude-2"], ONE, MergeMode::Autopilot, Some("claude-2"))
        .await;
    let state = rig
        .state_where("two reviewers to be on the review of claude-2", |state| {
            state.team(&review_team).is_some_and(|team| team.reviewers().len() == 2)
        })
        .await;
    let reviewer = state
        .team(&review_team)
        .unwrap()
        .reviewers()
        .iter()
        .find(|member| member.agent().name() == "inv-r1")
        .expect("inv-r1 reviews the item")
        .task()
        .clone();
    rig.status_is(&reviewer, TaskStatus::Running).await;
    let (open_team, _) = rig.run(&["glm-1"], ONE, MergeMode::Autopilot, None).await;
    let round = round_of_team(&rig.state(), &open_team);

    let answer = refusal(
        ask(
            &rig,
            Command::Add(AddRequest {
                round,
                agent: "inv-r1".parse().unwrap(),
            }),
        )
        .await,
    );
    rig.stop().await.unwrap();
    assert_eq!(
        answer,
        (
            FailureKind::Conflict,
            format!("inv-r1 runs {reviewer} now: add it when it is free")
        )
    );
}

/// The open round of team `team` of `state`.
fn round_of_team(state: &State, team: &agent_core::ids::TeamId) -> agent_core::ids::RoundId {
    state.team(team).unwrap().rounds()[0].id().clone()
}

// Rule: an open round whose crew has no task left to run (failed, or persisted as stopped while the round stays open)
// refuses `agent add` with the stopped-team line.
#[tokio::test]
async fn an_open_round_whose_crew_is_stopped_or_failed_is_refused_with_the_stopped_line() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "fail-tool"),
            normal("glm-1", "work"),
            investigator("inv-r1", APPROVE_SCENARIO),
            investigator("inv-r2", APPROVE_SCENARIO),
        ],
        5,
        true,
    )
    .await;
    configure(&rig, "\n[replacement]\nmode = \"off\"\n");
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.status_is(&tasks[0], TaskStatus::Failed).await;
    let round = round_of(&rig.state());

    let failed_answer = refusal(
        ask(
            &rig,
            Command::Add(AddRequest {
                round: round.clone(),
                agent: "glm-1".parse().unwrap(),
            }),
        )
        .await,
    );

    rig.stop().await.unwrap();
    let mut state = rig.state();
    state
        .find_task_mut(&tasks[0])
        .unwrap()
        .1
        .transition(TaskStatus::Stopped)
        .unwrap();
    std::fs::write(rig.home.state_file(), state.to_json().unwrap()).unwrap();
    rig.start().await;

    let stopped_answer = refusal(
        ask(
            &rig,
            Command::Add(AddRequest {
                round,
                agent: "glm-1".parse().unwrap(),
            }),
        )
        .await,
    );
    rig.stop().await.unwrap();

    let expected = (FailureKind::Conflict, format!("{team} is stopped: resume it first"));
    assert_eq!(failed_answer, expected);
    assert_eq!(stopped_answer, expected);
}

// Rule: an agent whose provider refused its run and paused it (or whose account is paused) is refused with the
// unavailable line once no run of it is going.
#[tokio::test]
async fn an_unavailable_agent_whose_provider_is_paused_is_refused_with_its_line() {
    let mut rig = Rig::new(
        &[
            normal("claude-2", "work"),
            normal("glm-1", "hold"),
            investigator("inv-r1", "turn-limit-quota"),
            investigator("inv-r2", APPROVE_SCENARIO),
        ],
        5,
        true,
    )
    .await;
    configure(&rig, "\n[limits]\nquota_pause_minutes = 600\n");
    rig.start().await;
    let (review_team, _) = rig
        .run(&["claude-2"], ONE, MergeMode::Autopilot, Some("claude-2"))
        .await;
    rig.state_where("inv-r1 to be paused by its provider", |state| {
        state.team(&review_team).is_some_and(|team| {
            team.reviewers()
                .iter()
                .any(|member| member.agent().name() == "inv-r1" && member.status() == TaskStatus::Paused)
        })
    })
    .await;
    let (open_team, _) = rig.run(&["glm-1"], ONE, MergeMode::Autopilot, None).await;
    let round = round_of_team(&rig.state(), &open_team);

    let answer = refusal(
        ask(
            &rig,
            Command::Add(AddRequest {
                round,
                agent: "inv-r1".parse().unwrap(),
            }),
        )
        .await,
    );
    rig.stop().await.unwrap();
    assert_eq!(
        answer,
        (
            FailureKind::Conflict,
            "inv-r1 takes no new work now: its provider or account is paused".to_owned()
        )
    );
}

// Rule: a worker of `[tiers] workers` that also has a run going in a team is refused as a worker before its run is
// checked.
#[tokio::test]
async fn a_worker_in_a_run_is_refused_as_a_worker_before_its_run() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "hold"),
            normal("glm-1", "hold"),
            normal("claude-2", "hold"),
            normal("worker-1", "hold"),
            investigator("inv-r1", APPROVE_SCENARIO),
            investigator("inv-r2", APPROVE_SCENARIO),
        ],
        5,
        true,
    )
    .await;
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    let text = config.replace(
        "normal = [\"claude-1\", \"glm-1\", \"claude-2\", \"worker-1\"]",
        "normal = [\"claude-1\", \"glm-1\", \"claude-2\"]\nworkers = [\"worker-1\"]",
    );
    assert_ne!(text, config, "the worker is listed in the configuration");
    std::fs::write(rig.home.config_file(), text).unwrap();
    rig.start().await;
    let (_, tasks_a) = rig
        .run(
            &["claude-1", "glm-1", "worker-1"],
            ONE,
            MergeMode::Autopilot,
            Some("claude-1"),
        )
        .await;
    rig.status_is(&tasks_a[2], TaskStatus::Running).await;
    let (open_team, _) = rig.run(&["claude-2"], ONE, MergeMode::Autopilot, None).await;
    let round = round_of_team(&rig.state(), &open_team);

    let answer = refusal(
        ask(
            &rig,
            Command::Add(AddRequest {
                round,
                agent: "worker-1".parse().unwrap(),
            }),
        )
        .await,
    );
    rig.stop().await.unwrap();
    assert_eq!(
        answer,
        (
            FailureKind::Invalid,
            "worker-1 is a worker of [tiers] workers: workers serve every team through delegate".to_owned()
        )
    );
}

/// Refuses team-add after optionally damaging the new checkout, exercising real git cleanup.
fn install_add_refusal(rig: &Rig, damage: bool) {
    use std::os::unix::fs::PermissionsExt;
    let wrapper = rig.home.root().join("refuse-add.sh");
    let sabotage = if damage {
        r#"member=""
while [[ $# -gt 0 ]]; do
    if [[ "$1" == --member ]]; then member="$2"; fi
    shift
done
wt=$(printf '%s' "$member" | sed -n 's/.*"worktree":"\([^"]*\)".*/\1/p')
rm "$wt/.git"
"#
    } else {
        ""
    };
    let real = crate::daemon::owner::fixture::agentbus_binary();
    std::fs::write(&wrapper, format!("#!/usr/bin/env bash\nset -euo pipefail\nif [[ \"$1\" == team-add ]]; then\n{sabotage}echo 'injected add refusal' >&2\nexit 1\nfi\nexec \"{}\" \"$@\"\n", real.display())).unwrap();
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o700)).unwrap();
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    let replaced = config.replace(
        &format!(r#"agentbus = "{}""#, real.display()),
        &format!(r#"agentbus = "{}""#, wrapper.display()),
    );
    assert_ne!(config, replaced);
    std::fs::write(rig.home.config_file(), replaced).unwrap();
}

/// A running team with all its items held and one free agent.
async fn refusal_rig(damage: bool) -> (Rig, agent_core::ids::TeamId) {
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
    install_add_refusal(&rig, damage);
    rig.start().await;
    let (team, tasks) = rig
        .run(&["claude-1", "glm-1"], PARALLEL, MergeMode::Autopilot, Some("claude-1"))
        .await;
    for task in tasks {
        rig.status_is(&task, TaskStatus::Running).await;
    }
    (rig, team)
}

#[tokio::test]
async fn a_bus_refusal_restores_the_live_crew_before_the_next_request() {
    let (mut rig, team) = refusal_rig(false).await;
    let round = round_of_team(&rig.state(), &team);
    let answer = refusal(
        ask(
            &rig,
            Command::Add(AddRequest {
                round,
                agent: "claude-9".parse().unwrap(),
            }),
        )
        .await,
    );
    assert_eq!(answer.0, FailureKind::Internal);
    let reply = ask(
        &rig,
        Command::Status(agent_core::protocol::StatusRequest { target: None }),
    )
    .await
    .unwrap();
    let (Reply::Teams { teams } | Reply::Overview { teams, .. }) = reply else {
        panic!("{reply:?}")
    };
    let members: Vec<_> = teams
        .iter()
        .find(|t| t.id == team)
        .unwrap()
        .members
        .iter()
        .map(|m| m.agent.name().to_owned())
        .collect();
    rig.stop().await.unwrap();
    assert_eq!(members, vec!["claude-1", "glm-1"], "live crew must be restored");
}

#[tokio::test]
async fn a_bus_refusal_reports_both_unfinished_cleanup_resources_and_its_cause() {
    let (mut rig, team) = refusal_rig(true).await;
    let round = round_of_team(&rig.state(), &team);
    let answer = refusal(
        ask(
            &rig,
            Command::Add(AddRequest {
                round,
                agent: "claude-9".parse().unwrap(),
            }),
        )
        .await,
    );
    rig.stop().await.unwrap();
    assert_eq!(answer.0, FailureKind::Internal);
    assert!(answer.1.contains("injected add refusal"), "{}", answer.1);
    assert!(answer.1.contains("cleanup incomplete"), "{}", answer.1);
    assert!(
        answer.1.contains("worktree") && answer.1.contains("branch") && answer.1.contains("agents/claude-9/task-"),
        "{}",
        answer.1
    );
}

#[tokio::test]
async fn a_reviewer_of_the_requested_team_is_already_in_that_team() {
    let mut rig = Rig::new(
        &[
            normal("claude-2", "work"),
            investigator("inv-r1", "hold"),
            investigator("inv-r2", APPROVE_SCENARIO),
        ],
        5,
        true,
    )
    .await;
    rig.start().await;
    let (team, _) = rig
        .run(&["claude-2"], ONE, MergeMode::Autopilot, Some("claude-2"))
        .await;
    let state = rig
        .state_where("reviewer assigned", |s| {
            s.team(&team).is_some_and(|t| t.reviewers().len() == 2)
        })
        .await;
    let reviewer = state
        .team(&team)
        .unwrap()
        .reviewers()
        .iter()
        .find(|m| m.agent().name() == "inv-r1")
        .unwrap()
        .task()
        .clone();
    rig.status_is(&reviewer, TaskStatus::Running).await;
    let answer = refusal(
        ask(
            &rig,
            Command::Add(AddRequest {
                round: round_of_team(&state, &team),
                agent: "inv-r1".parse().unwrap(),
            }),
        )
        .await,
    );
    rig.stop().await.unwrap();
    assert_eq!(
        answer,
        (
            FailureKind::Conflict,
            format!("inv-r1 is already in {team} as {reviewer}")
        )
    );
}

/// A list with no items.
const PLAIN: &str = "Fix the typo in the README.\n";

#[tokio::test]
async fn an_agent_from_a_closed_other_team_can_join() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "hold"),
            normal("glm-1", "hold"),
            normal("claude-9", "done"),
            investigator("inv-r1", APPROVE_SCENARIO),
            investigator("inv-r2", APPROVE_SCENARIO),
        ],
        5,
        true,
    )
    .await;
    rig.start().await;
    let (other, tasks) = rig.run(&["claude-9"], PLAIN, MergeMode::Autopilot, None).await;
    rig.status_is(&tasks[0], TaskStatus::Done).await;
    rig.stop().await.unwrap();

    let text = std::fs::read_to_string(rig.home.state_file()).unwrap();
    let mut val: serde_json::Value = serde_json::from_str(&text).unwrap();
    for team in val["teams"].as_array_mut().unwrap() {
        if team["id"] == other.to_string() && team["crew"]["kind"] == "solo" {
            team["crew"]["member"]["status"] = serde_json::json!("stopped");
        }
    }
    std::fs::write(rig.home.state_file(), serde_json::to_string(&val).unwrap()).unwrap();

    rig.start().await;
    let (team, _) = rig
        .run(&["claude-1", "glm-1"], PARALLEL, MergeMode::Autopilot, Some("claude-1"))
        .await;
    let state = rig.state();
    assert_eq!(state.find_task(&tasks[0]).unwrap().member.status(), TaskStatus::Stopped);
    let reply = ask(
        &rig,
        Command::Add(AddRequest {
            round: round_of_team(&rig.state(), &team),
            agent: "claude-9".parse().unwrap(),
        }),
    )
    .await;
    rig.stop().await.unwrap();
    assert!(
        matches!(reply, Ok(Reply::Added { team: ref added, .. }) if added == &team),
        "{reply:?}"
    );
}

#[tokio::test]
async fn an_agent_done_in_an_open_other_team_can_join() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "hold"),
            normal("glm-1", "hold"),
            normal("claude-8", "hold"),
            normal("claude-9", "hold"),
            investigator("inv-r1", APPROVE_SCENARIO),
            investigator("inv-r2", APPROVE_SCENARIO),
        ],
        5,
        true,
    )
    .await;
    rig.start().await;
    let (other, tasks) = rig
        .run(
            &["claude-1", "claude-9"],
            PARALLEL,
            MergeMode::Autopilot,
            Some("claude-1"),
        )
        .await;
    for task in &tasks {
        rig.status_is(task, TaskStatus::Running).await;
    }
    rig.stop().await.unwrap();
    let mut state = rig.state();
    let done = state
        .team(&other)
        .unwrap()
        .crew()
        .roster()
        .into_iter()
        .find(|(_, m)| m.agent().name() == "claude-9")
        .unwrap()
        .1
        .task()
        .clone();
    let mut member = state.find_task_mut(&done).unwrap().1;
    if member.status() == TaskStatus::Queued {
        member.transition(TaskStatus::Running).unwrap();
    }
    member.transition(TaskStatus::Done).unwrap();
    std::fs::write(rig.home.state_file(), state.to_json().unwrap()).unwrap();
    rig.start().await;
    let (team, _) = rig
        .run(&["glm-1", "claude-8"], PARALLEL, MergeMode::Autopilot, Some("glm-1"))
        .await;
    let state = rig.state();
    assert!(state.team(&other).unwrap().rounds()[0].is_open());
    assert_eq!(state.find_task(&done).unwrap().member.status(), TaskStatus::Done);
    let reply = ask(
        &rig,
        Command::Add(AddRequest {
            round: round_of_team(&state, &team),
            agent: "claude-9".parse().unwrap(),
        }),
    )
    .await;
    rig.stop().await.unwrap();
    assert!(
        matches!(reply, Ok(Reply::Added { team: ref added, .. }) if added == &team),
        "{reply:?}"
    );
}

/// A solo item waiting for a fix with an open pull request.
async fn open_solo() -> (Rig, agent_core::ids::TeamId, TaskId) {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work,sleep,hold"),
            normal("claude-9", "sleep,hold"),
            investigator("inv-r1", "verify:VERDICT: REQUEST_CHANGES\\nFINDINGS\\n1. [MAJOR] TDD-2 src/lib.rs:7 — missing case → add coverage\\n   CHECK: read src/lib.rs:7"),
            investigator("inv-r2", APPROVE_SCENARIO),
        ],
        5,
        true,
    ).await;
    let config = std::fs::read_to_string(rig.home.config_file())
        .unwrap()
        .replace("hang_minutes = 1\n", "hang_minutes = 100000\n");
    std::fs::write(
        rig.home.config_file(),
        format!("{config}\n[limits]\nlead_shift_minutes = 120\nidle_team_minutes = 100000\n[commit_reminder]\nlines = 0\ncut_after = 0\n"),
    )
    .unwrap();
    install_bus_refusal_wrapper(&rig);
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::NoMerge, None).await;
    rig.item_where("1.1", "solo pull request in fix pass", |phase| {
        matches!(phase, ItemPhase::Fixing { .. })
    })
    .await;
    rig.prompt(&tasks[0], 2).await;
    rig.status_is(&tasks[0], TaskStatus::Waiting).await;
    (rig, team, tasks[0].clone())
}

/// Adds the configured free agent and requires the solo promotion reply.
async fn grow_solo(rig: &Rig) -> TaskId {
    let reply = ask(
        rig,
        Command::Add(AddRequest {
            round: round_of(&rig.state()),
            agent: "claude-9".parse().unwrap(),
        }),
    )
    .await;
    assert!(
        matches!(
            &reply,
            Ok(Reply::Added {
                became_coordinator: true,
                ..
            })
        ),
        "{reply:?}"
    );
    let Reply::Added { task, lead, .. } = reply.unwrap() else {
        panic!("checked above")
    };
    assert_eq!(lead.as_str(), "claude-1");
    task
}

#[tokio::test]
async fn a_solo_with_an_open_pull_request_becomes_the_coordinator() {
    let (mut rig, team, solo) = open_solo().await;
    let before = rig.state();
    let old_round = before.team(&team).unwrap().rounds()[0].clone();
    let old_item = before.team(&team).unwrap().items()[0].clone();
    let checkout = rig.worktree(&solo);
    let branch = git(&checkout, &["branch", "--show-current"]);
    let session = before.find_task(&solo).unwrap().member.last_session().cloned();
    let member = grow_solo(&rig).await;
    let after = rig.state();
    let crew = after.team(&team).unwrap().crew();
    assert_eq!(crew.coordinator().unwrap().task(), &solo);
    assert_eq!(after.find_task(&member).unwrap().role, agent_core::kinds::Role::Member);
    assert_eq!(after.find_task(&solo).unwrap().member.last_session().cloned(), session);
    assert_eq!(after.team(&team).unwrap().rounds()[0], old_round);
    assert_eq!(after.team(&team).unwrap().items()[0], old_item);
    assert_eq!(rig.worktree(&solo), checkout);
    assert_eq!(git(&checkout, &["branch", "--show-current"]), branch);
    let reply = ask(
        &rig,
        Command::Status(agent_core::protocol::StatusRequest { target: None }),
    )
    .await
    .unwrap();
    let (Reply::Teams { teams } | Reply::Overview { teams, .. }) = reply else {
        panic!("{reply:?}")
    };
    let members: Vec<_> = teams
        .iter()
        .find(|t| t.id == team)
        .unwrap()
        .members
        .iter()
        .filter(|m| {
            matches!(
                m.role,
                agent_core::kinds::Role::Coordinator | agent_core::kinds::Role::Member
            )
        })
        .map(|m| m.agent.name().to_owned())
        .collect();
    assert_eq!(members, vec!["claude-1", "claude-9"]);
    let prompt = rig.prompt(&solo, 3).await;
    assert!(prompt.contains("# Your role: coordinator"), "{prompt}");
    assert_eq!(
        rig.state().find_task(&solo).unwrap().member.last_session().cloned(),
        session
    );
    rig.stop().await.unwrap();
}

/// Sends the human's word to `task`, which wakes it as a reported resume.
async fn say_to(rig: &Rig, task: &TaskId) {
    let said = ask(
        rig,
        Command::Say(agent_core::protocol::SayRequest {
            target: Target::Task(task.clone()),
            text: "Go on with the next step.".to_owned().try_into().unwrap(),
        }),
    )
    .await
    .unwrap();
    assert!(matches!(said, Reply::Applied { .. }), "{said:?}");
}

#[tokio::test]
async fn a_promoted_solo_gets_the_role_on_one_reported_resume_only() {
    let (mut rig, _team, solo) = open_solo().await;
    grow_solo(&rig).await;
    let granted = rig.prompt(&solo, 3).await;
    assert!(granted.contains("# Your role: coordinator"), "{granted}");
    std::fs::write(rig.worktree(&solo).join(".fake-continue"), "").unwrap();
    rig.status_is(&solo, TaskStatus::Waiting).await;
    say_to(&rig, &solo).await;
    let next = rig.prompt(&solo, 4).await;
    assert!(!next.contains("# Your role: coordinator"), "{next}");
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn a_daemon_restart_gives_the_coordinator_role_once_more() {
    let (mut rig, _team, solo) = open_solo().await;
    grow_solo(&rig).await;
    let granted = rig.prompt(&solo, 3).await;
    assert!(granted.contains("# Your role: coordinator"), "{granted}");
    std::fs::write(rig.worktree(&solo).join(".fake-continue"), "").unwrap();
    rig.status_is(&solo, TaskStatus::Waiting).await;
    rig.stop().await.unwrap();
    rig.start().await;
    say_to(&rig, &solo).await;
    let after_restart = rig.prompt(&solo, 4).await;
    assert!(after_restart.contains("# Your role: coordinator"), "{after_restart}");
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn solo_growth_handles_chat_failure_without_terminating_daemon() {
    let (mut rig, team, solo) = open_solo().await;
    refuse_solo_bus_operation(&rig, "send");
    let member = grow_solo(&rig).await;
    let after = rig.state();
    let crew = after.team(&team).unwrap().crew();
    assert_eq!(crew.coordinator().unwrap().task(), &solo);
    assert_eq!(after.find_task(&member).unwrap().role, agent_core::kinds::Role::Member);
    assert!(rig.home.root().join("solo-operation-refused").exists());
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn the_bus_team_is_created_with_the_coordinator_as_lead_and_both_members() {
    let (mut rig, team, solo) = open_solo().await;
    let member = grow_solo(&rig).await;
    let bus = AgentBus::new(
        Program::from_str(crate::daemon::owner::fixture::agentbus_binary().to_str().unwrap()).unwrap(),
        AbsolutePath::from_str(rig.home.root().to_str().unwrap()).unwrap(),
    );
    let on_bus = bus.team_get(&team).await.unwrap();
    assert_eq!(on_bus.lead, Some("claude-1".parse().unwrap()));
    assert_eq!(on_bus.members.len(), 2);
    assert_eq!(on_bus.members[&"claude-1".parse().unwrap()].task, solo);
    assert_eq!(on_bus.members[&"claude-9".parse().unwrap()].task, member);
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn the_team_is_told_once_that_the_solo_became_a_team() {
    let (mut rig, team, solo) = open_solo().await;
    let member = grow_solo(&rig).await;
    let expected = format!(
        "`claude-9` (normal) joined `{solo}`'s team as `{member}`. You coordinate now: your item, round, branch and pull request stay with you. The harness gives `claude-9` the next item that is ready; integrate its branch as a member's."
    );
    let messages = bus_messages(&rig);
    let notices: Vec<_> = messages
        .iter()
        .filter(|m| m["text"].as_str().is_some_and(|s| s.contains("You coordinate now:")))
        .collect();
    assert_eq!(notices.len(), 1, "{messages:?}");
    assert_eq!(notices[0]["text"].as_str().unwrap().trim(), expected);
    assert_eq!(notices[0]["from"], "agentbus");
    assert_eq!(notices[0]["to"], format!("team:{team}"));
    assert_eq!(messages.iter().filter(|m| m["kind"] == "member_added").count(), 0);
    rig.stop().await.unwrap();
}

/// Installs a configurable wrapper around the bus binary to simulate injected failures.
fn install_bus_refusal_wrapper(rig: &Rig) {
    use std::os::unix::fs::PermissionsExt;
    let wrapper = rig.home.root().join("refuse-solo.sh");
    let marker = rig.home.root().join("solo-operation-refused");
    let real = crate::daemon::owner::fixture::agentbus_binary();
    let root = rig.home.root().to_path_buf();
    std::fs::write(&wrapper, format!("#!/usr/bin/env bash\nset -euo pipefail\nif [[ -f \"{}/refuse-$1\" ]]; then\n touch \"{}\"\n echo 'injected solo refusal' >&2\n exit 1\nfi\nexec \"{}\" \"$@\"\n", root.display(), marker.display(), real.display())).unwrap();
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o700)).unwrap();
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    std::fs::write(
        rig.home.config_file(),
        config.replace(
            &format!("agentbus = \"{}\"", real.display()),
            &format!("agentbus = \"{}\"", wrapper.display()),
        ),
    )
    .unwrap();
}

/// Refuses one bus operation, recording that the daemon tried it.
fn refuse_solo_bus_operation(rig: &Rig, operation: &str) {
    if operation == "claim-lead-and-team-done" {
        std::fs::write(rig.home.root().join("refuse-claim-lead"), "").unwrap();
        std::fs::write(rig.home.root().join("refuse-team-done"), "").unwrap();
    } else {
        std::fs::write(rig.home.root().join(format!("refuse-{operation}")), "").unwrap();
    }
}

#[tokio::test]
async fn a_failed_bus_team_creation_leaves_the_solo_as_before() {
    for operation in ["team-create", "claim-lead", "claim-lead-and-team-done"] {
        let mut rig = Rig::new(
            &[
                normal("claude-1", "hold"),
                normal("claude-9", "hold"),
                investigator("inv-r1", APPROVE_SCENARIO),
                investigator("inv-r2", APPROVE_SCENARIO),
            ],
            5,
            true,
        )
        .await;
        install_bus_refusal_wrapper(&rig);
        refuse_solo_bus_operation(&rig, operation);
        rig.start().await;
        let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::NoMerge, None).await;
        rig.status_is(&tasks[0], TaskStatus::Running).await;
        let before = rig.state().team(&team).unwrap().crew().clone();
        let branches = git(&rig.repo, &["branch", "--format=%(refname)"]);
        let worktrees = git(&rig.repo, &["worktree", "list", "--porcelain"]);
        let answer = refusal(
            ask(
                &rig,
                Command::Add(AddRequest {
                    round: round_of(&rig.state()),
                    agent: "claude-9".parse().unwrap(),
                }),
            )
            .await,
        );
        assert_eq!(answer.0, FailureKind::Internal);
        assert!(
            rig.home.root().join("solo-operation-refused").exists(),
            "{operation} was attempted: {answer:?}"
        );
        assert_eq!(rig.state().team(&team).unwrap().crew(), &before);
        assert_eq!(git(&rig.repo, &["branch", "--format=%(refname)"]), branches);
        assert_eq!(git(&rig.repo, &["worktree", "list", "--porcelain"]), worktrees);
        if operation == "claim-lead" {
            let state: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(rig.home.root().join("bus/state.json")).unwrap())
                    .unwrap();
            assert_eq!(state["teams"][team.as_str()]["done"], true);
        }
        if operation == "claim-lead-and-team-done" {
            assert!(answer.1.contains("cannot claim the coordinator"), "{answer:?}");
            assert!(answer.1.contains("cannot end the bus team"), "{answer:?}");
            let state: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(rig.home.root().join("bus/state.json")).unwrap())
                    .unwrap();
            assert_eq!(state["teams"][team.as_str()]["done"], false);
        }
        rig.stop().await.unwrap();
    }
}

#[tokio::test]
async fn a_grown_solo_past_its_shift_trades_with_the_added_member() {
    let (mut rig, team, solo) = open_solo().await;
    let added = grow_solo(&rig).await;
    rig.advance_history_days(1);
    let state = rig
        .state_where("added agent coordinates the grown solo", |state| {
            state
                .find_task(&solo)
                .is_some_and(|t| t.member.agent().name() == "claude-9")
        })
        .await;
    assert_eq!(state.find_task(&added).unwrap().member.agent().name(), "claude-1");
    assert_eq!(state.team(&team).unwrap().crew().coordinator().unwrap().task(), &solo);
    assert!(rig.prompt(&solo, 3).await.contains("# Your role: coordinator"));
    let bus: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(rig.home.root().join("bus/state.json")).unwrap()).unwrap();
    assert_eq!(bus["teams"][team.as_str()]["lead"], "claude-9");
    rig.stop().await.unwrap();
}

/// Installs a bus wrapper that refuses the operations named by `refuse-<operation>` markers and, once `break-state` exists,
/// moves the daemon's `state.json` aside and puts a directory in its place right after a `team-create` was answered: the
/// save that follows the bus team then fails.
fn install_state_breaking_wrapper(rig: &Rig) {
    use std::os::unix::fs::PermissionsExt;
    let wrapper = rig.home.root().join("break-state.sh");
    let real = crate::daemon::owner::fixture::agentbus_binary();
    let root = rig.home.root().to_path_buf();
    let state = rig.home.state_file();
    let script = format!(
        "#!/usr/bin/env bash\nset -euo pipefail\nif [[ -f \"{root}/refuse-$1\" ]]; then\n echo 'injected refusal' >&2\n exit 1\nfi\n\"{real}\" \"$@\"\nif [[ \"$1\" == team-create && -f \"{root}/break-state\" ]]; then\n mv \"{state}\" \"{state}.kept\"\n mkdir \"{state}\"\nfi\n",
        root = root.display(),
        real = real.display(),
        state = state.display(),
    );
    std::fs::write(&wrapper, script).unwrap();
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o700)).unwrap();
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    std::fs::write(
        rig.home.config_file(),
        config.replace(
            &format!("agentbus = \"{}\"", real.display()),
            &format!("agentbus = \"{}\"", wrapper.display()),
        ),
    )
    .unwrap();
}

#[tokio::test]
async fn a_failed_save_after_the_solo_became_a_team_ends_its_bus_team() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "hold"),
            normal("claude-9", "hold"),
            investigator("inv-r1", APPROVE_SCENARIO),
            investigator("inv-r2", APPROVE_SCENARIO),
        ],
        5,
        true,
    )
    .await;
    install_state_breaking_wrapper(&rig);
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::NoMerge, None).await;
    rig.status_is(&tasks[0], TaskStatus::Running).await;
    std::fs::write(rig.home.root().join("break-state"), "").unwrap();
    let answer = ask(
        &rig,
        Command::Add(AddRequest {
            round: round_of(&rig.state()),
            agent: "claude-9".parse().unwrap(),
        }),
    )
    .await;
    let stopped = rig.stop().await;
    let bus: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(rig.home.root().join("bus/state.json")).unwrap()).unwrap();
    assert_eq!(bus["teams"][team.as_str()]["done"], true, "{answer:?} {stopped:?}");
}

#[tokio::test]
async fn a_refused_cleanup_after_a_failed_save_leaves_the_bus_team_open() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "hold"),
            normal("claude-9", "hold"),
            investigator("inv-r1", APPROVE_SCENARIO),
            investigator("inv-r2", APPROVE_SCENARIO),
        ],
        5,
        true,
    )
    .await;
    install_state_breaking_wrapper(&rig);
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::NoMerge, None).await;
    rig.status_is(&tasks[0], TaskStatus::Running).await;
    std::fs::write(rig.home.root().join("break-state"), "").unwrap();
    std::fs::write(rig.home.root().join("refuse-team-done"), "").unwrap();
    let answer = ask(
        &rig,
        Command::Add(AddRequest {
            round: round_of(&rig.state()),
            agent: "claude-9".parse().unwrap(),
        }),
    )
    .await;
    let stopped = rig.stop().await;
    let bus: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(rig.home.root().join("bus/state.json")).unwrap()).unwrap();
    assert_eq!(bus["teams"][team.as_str()]["done"], false, "{answer:?} {stopped:?}");
}

#[tokio::test]
async fn a_failed_solo_growth_notice_is_retried_once_the_bus_recovers() {
    let (mut rig, team, solo) = open_solo().await;
    refuse_solo_bus_operation(&rig, "send");
    let member = grow_solo(&rig).await;
    let notices = || {
        bus_messages(&rig)
            .iter()
            .filter(|m| m["text"].as_str().is_some_and(|s| s.contains("You coordinate now:")))
            .count()
    };
    assert_eq!(notices(), 0, "the refused notice was not written");
    std::fs::remove_file(rig.home.root().join("refuse-send")).unwrap();
    rig.wait_for("the held solo growth notice to reach the team", || notices() == 1)
        .await;
    let messages = bus_messages(&rig);
    let notice = messages
        .iter()
        .find(|m| m["text"].as_str().is_some_and(|s| s.contains("You coordinate now:")))
        .unwrap();
    assert_eq!(notice["to"], format!("team:{team}"));
    assert!(
        notice["text"]
            .as_str()
            .unwrap()
            .contains(&format!("`{solo}`'s team as `{member}`"))
    );
    rig.stop().await.unwrap();
}
