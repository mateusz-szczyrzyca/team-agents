//! A split approved by the harness tells the coordinator and the member which parts it has and that part a is the open
//! round's work.

use super::rig::{CHAIN, ONE, Rig, investigator, normal, open_store};
use agent_core::ids::{ItemId, TaskId, TeamId};
use agent_core::state::split::keeping::ProposalKeeping;
use agent_core::state::{ItemPhase, MergeMode};
use agent_core::status::TaskStatus;

/// A valid proposal of `count` parts for item 1.1.
fn proposal(count: usize) -> serde_json::Value {
    let parts = (0..count)
        .map(|index| {
            serde_json::json!({
                "title": format!("Part {index}"),
                "delivers": format!("Independent deliverable {index}"),
                "checks": format!("Read {index}"),
                "depends_on": if index == 0 { vec![] } else { vec!["a"] },
                "estimate": {"amount": 100, "unit": "lines"}
            })
        })
        .collect::<Vec<_>>();
    serde_json::json!({"parent": "1.1", "scope": {"kind": "unchanged"}, "parts": parts})
}

/// A valid proposal to split item 1.2 into two parts.
fn second_item_proposal() -> serde_json::Value {
    serde_json::json!({"parent": "1.2", "scope": {"kind": "unchanged"}, "parts": [
        {"title": "First", "delivers": "Independent first deliverable", "checks": "Read first",
         "depends_on": [], "estimate": {"amount": 100, "unit": "lines"}},
        {"title": "Second", "delivers": "Independent second deliverable", "checks": "Read second",
         "depends_on": ["a"], "estimate": {"amount": 100, "unit": "lines"}}
    ]})
}

fn second() -> ItemId {
    "1.2".parse().unwrap()
}

/// A team whose coordinator runs `script` and whose member sleeps.
async fn team_with(script: &'static str) -> Rig {
    Rig::new(
        &[
            investigator("inv-lead", script),
            normal("claude-1", "sleep"),
            investigator("inv-r1", "done:VERDICT: APPROVE"),
            investigator("inv-r2", "done:VERDICT: APPROVE"),
        ],
        5,
        true,
    )
    .await
}

/// A chain team whose coordinator runs `script`, with the proposal `second` in the home.
async fn chain_team(script: &'static str) -> Rig {
    let rig = Rig::new(
        &[
            investigator("inv-lead", script),
            normal("claude-1", "sleep"),
            investigator("inv-r1", "done:VERDICT: APPROVE"),
            investigator("inv-r2", "done:VERDICT: APPROVE"),
        ],
        5,
        true,
    )
    .await;
    let dir = rig.home.root().join("fake-proposals");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("second.json"), second_item_proposal().to_string()).unwrap();
    rig
}

/// Writes the split proposal of item 1.1 into the task directories of `tasks`, as an asking member and its
/// coordinator did.
fn write_proposal(rig: &Rig, tasks: &[TaskId], value: &serde_json::Value) {
    for task in tasks {
        let dir = rig.home.task_dir(task);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("split-proposal-1.1.json"), value.to_string()).unwrap();
    }
}

/// Waits until the member `claude-1` of `team` sleeps on the bus, so an approval notice reaches a sleeping member.
async fn wait_member_sleeping(rig: &Rig, team: &TeamId) {
    rig.wait_for("claude-1 to sleep on the bus", || {
        let Ok(text) = std::fs::read_to_string(rig.home.root().join("bus/state.json")) else {
            return false;
        };
        let Ok(state) = serde_json::from_str::<serde_json::Value>(&text) else {
            return false;
        };
        state["teams"][team.as_str()]["members"]["claude-1"]["state"] == "sleeping"
    })
    .await;
}

/// Runs a split of item 1.1 into `parts` parts whose member asked for the split and sleeps before the approval.
async fn approve_split_after_member_sleeps(parts: usize) -> (Rig, TeamId, Vec<TaskId>) {
    let mut rig = team_with("hold-done:SPLIT: 1.1,sleep").await;
    rig.start().await;
    let (id, tasks) = rig
        .run(&["inv-lead", "claude-1"], ONE, MergeMode::Autopilot, None)
        .await;
    rig.prompt(&tasks[1], 1).await;
    rig.status_is(&tasks[1], TaskStatus::Waiting).await;
    wait_member_sleeping(&rig, &id).await;
    write_proposal(&rig, &tasks, &proposal(parts));
    std::fs::write(rig.home.root().join("fake-continue"), "").unwrap();
    rig.prompt(&tasks[0], 2).await;
    rig.prompt(&tasks[1], 2).await;
    rig.stop().await.unwrap();
    (rig, id, tasks)
}

/// The messages the bus of `rig` wrote, one JSON object per line.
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

/// The messages that approve the split of `item`.
fn approvals<'a>(messages: &'a [serde_json::Value], item: &str) -> Vec<&'a serde_json::Value> {
    let needle = format!("The harness approved the split of item {item} ");
    messages
        .iter()
        .filter(|message| message["text"].as_str().is_some_and(|text| text.contains(&needle)))
        .collect()
}

// Rule (#784): when the harness approves a split by itself, the coordinator and the member of the item are told at
// once which parts the item has and that part a is the work of the open round.
#[tokio::test]
async fn an_approved_split_is_told_to_the_coordinator_and_the_member() {
    let (rig, id, _) = approve_split_after_member_sleeps(2).await;

    let state = rig.state();
    assert_eq!(state.team(&id).unwrap().splits().len(), 1);
    let messages = bus_messages(&rig);
    let told = approvals(&messages, "1.1");
    assert_eq!(told.len(), 2, "{messages:?}");
    let mut tos: Vec<String> = told
        .iter()
        .map(|message| message["to"].as_str().unwrap().to_owned())
        .collect();
    tos.sort();
    assert_eq!(tos, ["claude-1", "inv-lead"]);
    for message in told {
        let text = message["text"].as_str().unwrap();
        assert!(text.contains("into 1.1a, 1.1b."), "{text}");
        assert!(
            text.contains("Part 1.1a is now the work of the open round of claude-1"),
            "{text}"
        );
    }
}

// Rule (#784): a lead that is also the assignee of the item is told once, not twice.
#[tokio::test]
async fn a_lead_that_is_also_the_assignee_is_told_once() {
    let mut rig = Rig::new(
        &[
            investigator("inv-lead", "proposal:good,sleep"),
            normal("claude-1", "sleep"),
            investigator("inv-r1", "done:VERDICT: APPROVE"),
            investigator("inv-r2", "done:VERDICT: APPROVE"),
        ],
        5,
        true,
    )
    .await;
    let dir = rig.home.root().join("fake-proposals");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("good.json"), proposal(2).to_string()).unwrap();
    rig.start().await;
    let (id, _) = rig
        .run(
            &["inv-lead", "claude-1"],
            &format!("{ONE}\nTier: investigator\n"),
            MergeMode::Autopilot,
            None,
        )
        .await;
    let state = rig
        .state_where("the coordinator's item split", |state| {
            state.team(&id).is_some_and(|team| team.splits().len() == 1)
        })
        .await;
    rig.stop().await.unwrap();

    let team = state.team(&id).unwrap();
    assert!(matches!(
        team.item("1.1".parse().unwrap()).unwrap().phase(),
        ItemPhase::InProgress { assignee, .. } if assignee.as_str() == "inv-lead"
    ));
    let messages = bus_messages(&rig);
    let told = approvals(&messages, "1.1");
    assert_eq!(told.len(), 1, "{messages:?}");
    assert_eq!(told[0]["to"].as_str(), Some("inv-lead"));
    let text = told[0]["text"].as_str().unwrap();
    assert!(text.contains("into 1.1a, 1.1b."), "{text}");
    assert!(
        text.contains("Part 1.1a is now the work of the open round of inv-lead"),
        "{text}"
    );
}

// Rule (#784, narrowed by human verdict D473): a member that did not write a proposal file is not told and not woken.
#[tokio::test]
async fn a_member_that_did_not_ask_for_the_split_is_not_told() {
    let mut rig = team_with("proposal:good,sleep").await;
    let dir = rig.home.root().join("fake-proposals");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("good.json"), proposal(2).to_string()).unwrap();
    rig.start().await;
    let (id, tasks) = rig
        .run(&["inv-lead", "claude-1"], ONE, MergeMode::Autopilot, None)
        .await;

    rig.prompt(&tasks[0], 2).await;
    rig.status_is(&tasks[0], TaskStatus::Waiting).await;
    rig.stop().await.unwrap();

    let state = rig.state();
    assert_eq!(state.team(&id).unwrap().splits().len(), 1);
    let messages = bus_messages(&rig);
    let told = approvals(&messages, "1.1");
    assert_eq!(told.len(), 1, "{messages:?}");
    assert_eq!(told[0]["to"].as_str(), Some("inv-lead"));
    assert_eq!(state.find_task(&tasks[1]).unwrap().member.runs().len(), 1);
}

// Rule (#784): the notice names every part in order, part a first.
#[tokio::test]
async fn an_approved_three_part_split_names_all_parts() {
    let (rig, _, _) = approve_split_after_member_sleeps(3).await;

    let messages = bus_messages(&rig);
    let told = approvals(&messages, "1.1");
    assert_eq!(told.len(), 2, "{messages:?}");
    for message in told {
        let text = message["text"].as_str().unwrap();
        assert!(text.contains("into 1.1a, 1.1b, 1.1c."), "{text}");
        let a = text.find("1.1a").unwrap();
        let b = text.find("1.1b").unwrap();
        let c = text.find("1.1c").unwrap();
        assert!(a < b && b < c, "{text}");
        assert!(
            text.contains("Part 1.1a is now the work of the open round of claude-1"),
            "{text}"
        );
    }
}

// Rule (#784): a proposal that cannot be activated tells nothing new.
#[tokio::test]
async fn a_split_that_cannot_be_activated_tells_no_approval() {
    let mut rig = chain_team("sleep").await;
    rig.start().await;
    let (id, _) = rig
        .run(&["inv-lead", "claude-1"], CHAIN, MergeMode::Autopilot, None)
        .await;
    rig.item_where("1.1", "the first item in progress", |phase| {
        matches!(phase, ItemPhase::InProgress { .. })
    })
    .await;
    rig.stop().await.unwrap();

    let mut state = rig.state();
    let keeping = ProposalKeeping::new(second_item_proposal().to_string()).unwrap();
    state
        .team_mut(&id)
        .unwrap()
        .keep_split_proposal(second(), keeping)
        .unwrap();
    let store = open_store(&rig).await;
    store.save(&state).await.unwrap();
    drop(store);

    rig.start().await;
    rig.state_where("the proposal dropped", |state| {
        state.team(&id).unwrap().split_proposal(second()).is_none()
    })
    .await;
    rig.stop().await.unwrap();

    let messages = bus_messages(&rig);
    assert!(approvals(&messages, "1.2").is_empty(), "{messages:?}");
}
