//! A split of an item that has no open working round never stops the daemon (#622): its `SPLIT:` line is refused and told
//! like the other refusals, and a saved proposal that can no longer be activated is dropped at the start.

use super::rig::{CHAIN, Rig, investigator, normal, open_store};
use agent_core::ids::ItemId;
use agent_core::state::{ItemPhase, MergeMode};

/// A proposal to split item 1.2 into two parts, valid in every other respect.
fn second_item_proposal() -> serde_json::Value {
    serde_json::json!({"parent":"1.2", "scope":{"kind":"unchanged"}, "parts":[
        {"title":"First", "delivers":"Independent first deliverable", "checks":"Read first",
         "depends_on":[], "estimate":{"amount":100,"unit":"lines"}},
        {"title":"Second", "delivers":"Independent second deliverable", "checks":"Read second",
         "depends_on":["a"], "estimate":{"amount":100,"unit":"lines"}}
    ]})
}

/// A team of the chain whose coordinator runs `script`, with the proposal `second` in the home.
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

fn second() -> ItemId {
    "1.2".parse().unwrap()
}

// Rule: a coordinator that proposes to split an item still pending (the chain starts 1.2 only after 1.1 merges) is told
// why the line is refused and woken for it; nothing is saved, the item is not split, and the daemon goes on.
#[tokio::test]
async fn a_split_of_a_pending_item_is_refused_and_told_and_the_daemon_goes_on() {
    let mut rig = chain_team("proposal-for:1.2:second,sleep").await;
    rig.start().await;
    let (id, tasks) = rig
        .run(&["inv-lead", "claude-1"], CHAIN, MergeMode::Autopilot, None)
        .await;

    // The second run of the coordinator exists only because the refusal woke it.
    rig.prompt(&tasks[0], 2).await;
    let state = rig.state();
    rig.stop().await.unwrap();

    let team = state.team(&id).unwrap();
    assert!(team.split_proposal(second()).is_none(), "nothing is saved");
    assert!(team.splits().is_empty());
    assert!(matches!(team.item(second()).unwrap().phase(), ItemPhase::Pending));
    let messages = std::fs::read_to_string(rig.home.root().join("bus/messages.jsonl")).unwrap();
    assert!(messages.contains("Item 1.2 has no open round"), "{messages}");
    assert!(!rig.home.questions_file(&tasks[0], std::num::NonZeroU32::MIN).exists());
}

// Rule: a proposal saved before this fix for an item without an open working round (the state #622 left behind) does not
// stop the daemon at its start: the decision that cannot be activated drops the proposal and the team goes on.
#[tokio::test]
async fn a_saved_proposal_that_cannot_be_activated_is_dropped_at_the_start() {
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
    let keeping =
        agent_core::state::split::keeping::ProposalKeeping::new(second_item_proposal().to_string()).unwrap();
    state
        .team_mut(&id)
        .unwrap()
        .keep_split_proposal(second(), keeping)
        .unwrap();
    let store = open_store(&rig).await;
    store.save(&state).await.unwrap();
    drop(store);

    rig.start().await;
    let state = rig
        .state_where("the proposal dropped", |state| {
            state.team(&id).unwrap().split_proposal(second()).is_none()
        })
        .await;
    rig.stop().await.unwrap();

    assert!(state.team(&id).unwrap().splits().is_empty());
}
