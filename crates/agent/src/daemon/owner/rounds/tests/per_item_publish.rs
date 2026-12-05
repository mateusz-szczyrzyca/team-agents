//! A team in the per-item mode publishes each finished item on its own pull request, from the branch of the member that
//! finished it, and its coordinator never runs the gate.

use agent_core::ids::TeamId;
use agent_core::state::{ItemPhase, ItemProgress, MergeMode, State};

use super::rig::{PARALLEL, Rig, investigator, normal};

/// A reviewer that approves.
const APPROVING: &str = "verify:VERDICT: APPROVE\\nSUMMARY: fine";

/// The pull request branch of item `id` of `team` in `state`, once it is in review.
fn review_branch(state: &State, team: &TeamId, id: &str) -> String {
    let progress: &ItemProgress = state.team(team).unwrap().item(id.parse().unwrap()).unwrap();
    let ItemPhase::InReview { pr, .. } = progress.phase() else {
        panic!("item {id} is not in review: {:?}", progress.phase())
    };
    pr.branch.to_string()
}

// Rule: with `publication = "per-item"` each member's finished item opens its own pull request on the member's item branch;
// the coordinator, which sleeps, is not waited for and runs no gate.
#[tokio::test]
async fn each_finished_item_opens_its_own_pull_request_from_its_members_branch() {
    let mut rig = Rig::new(
        &[
            investigator("inv-lead", "sleep"),
            normal("claude-1", "work"),
            normal("claude-2", "work"),
            investigator("inv-r1", APPROVING),
            investigator("inv-r2", APPROVING),
        ],
        5,
        true,
    )
    .await;
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    std::fs::write(rig.home.config_file(), format!("{config}publication = \"per-item\"\n")).unwrap();
    rig.start().await;

    let (team, tasks) = rig
        .run(
            &["inv-lead", "claude-1", "claude-2"],
            PARALLEL,
            MergeMode::NoMerge,
            Some("inv-lead"),
        )
        .await;
    let state = rig
        .state_where("both items in review", |state| {
            state.team(&team).is_some_and(|team| {
                ["1.1", "2.1"].iter().all(|id| {
                    team.item(id.parse().unwrap())
                        .is_some_and(|item| matches!(item.phase(), ItemPhase::InReview { .. }))
                })
            })
        })
        .await;
    let coordinator_gate = rig.home.root().join("tasks").join(tasks[0].as_str()).join("gate.json");
    rig.stop().await.unwrap();

    let first = review_branch(&state, &team, "1.1");
    let second = review_branch(&state, &team, "2.1");
    assert!(first.starts_with("agents/claude-"), "{first}");
    assert!(second.starts_with("agents/claude-"), "{second}");
    assert_ne!(first, second);
    let mut pulls = rig.github.pulls();
    assert_eq!(pulls.len(), 2, "{pulls:#?}");
    pulls.sort_by(|a, b| a.head.cmp(&b.head));
    let mut heads = [first.clone(), second.clone()];
    heads.sort();
    assert_eq!(pulls.iter().map(|pull| pull.head.clone()).collect::<Vec<_>>(), heads);
    let of_first = pulls.iter().find(|pull| pull.head == first).unwrap();
    assert!(
        of_first.title.contains("1.1") && !of_first.title.contains("2.1"),
        "{}",
        of_first.title
    );
    assert!(
        !coordinator_gate.exists(),
        "the coordinator ran a gate: {}",
        coordinator_gate.display()
    );
}
