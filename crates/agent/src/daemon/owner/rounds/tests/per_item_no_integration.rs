//! A team in the per-item mode skips integration-only paths: merging one item does not resend `MemberFinished` for
//! another finished item, and a coordinator's `DELIVERED: #N` claim is refused so the item keeps its own PR flow.

use std::fmt::Write as _;

use agent_core::state::{Completion, ItemPhase, MergeMode, PullRequest, RunState};

use super::rig::{PARALLEL, Rig, investigator, normal};

/// A reviewer that approves every pull request.
const APPROVING: &str = "done:VERDICT: APPROVE\\nSUMMARY: fine";

/// The refusal text expected inside `DeliveryRefused` for a `PerItem` team.
const PER_ITEM_REFUSAL: &str =
    "this team publishes each item from its own branch; nothing is delivered through another pull request";

/// Returns the bus messages sent by `agentbus` to `recipient`, oldest first.
fn bus_messages_to(rig: &Rig, recipient: &str) -> Vec<String> {
    let text = std::fs::read_to_string(rig.home.root().join("bus/messages.jsonl")).unwrap_or_default();
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .filter(|message| message["from"] == "agentbus" && message["to"] == recipient)
        .map(|message| message["text"].as_str().unwrap().to_owned())
        .collect()
}

/// The pull request attached to an item phase once its PR has opened.
fn pull_of(phase: &ItemPhase) -> Option<&PullRequest> {
    match phase {
        ItemPhase::InReview { pr, .. }
        | ItemPhase::Fixing { pr, .. }
        | ItemPhase::Approved { pr, .. }
        | ItemPhase::Done {
            completion: Completion::Merged { pr, .. },
        } => Some(pr),
        ItemPhase::Pending | ItemPhase::InProgress { .. } | ItemPhase::Done { .. } => None,
    }
}

// Rule: in the per-item mode, merging m1's item 1.1 does not resend `MemberFinished` to the coordinator for m2's
// finished item 2.1, and 2.1 gets its own pull request on m2's branch.
#[tokio::test]
async fn merging_one_item_does_not_resend_member_finished_in_per_item_mode() {
    let mut rig = Rig::new(
        &[
            investigator("inv-lead", "sleep"),
            normal("claude-1", "work"),
            normal("claude-2", "script:per-item-m2-clean"),
            investigator("inv-r1", APPROVING),
            investigator("inv-r2", APPROVING),
        ],
        5,
        true,
    )
    .await;
    let mut config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    writeln!(config, "publication = \"per-item\"").unwrap();
    std::fs::write(rig.home.config_file(), config).unwrap();
    let scripts_dir = rig.home.root().join("fake-scripts");
    std::fs::create_dir_all(&scripts_dir).unwrap();
    std::fs::write(
        scripts_dir.join("per-item-m2-clean.sh"),
        "set -eu\n\
         echo 'item 2.1' > item-2-1.txt\n\
         git add item-2-1.txt\n\
         export GIT_AUTHOR_NAME=Fake GIT_AUTHOR_EMAIL=fake@example.com GIT_COMMITTER_NAME=Fake GIT_COMMITTER_EMAIL=fake@example.com\n\
         git -c commit.gpgsign=false commit -q -m 'Item 2.1'\n",
    )
    .unwrap();
    rig.start().await;

    let (team, _tasks) = rig
        .run(
            &["inv-lead", "claude-1", "claude-2"],
            PARALLEL,
            MergeMode::Autopilot,
            Some("inv-lead"),
        )
        .await;
    let state = rig
        .state_where("1.1 merges and 2.1 has its own pull request", |state| {
            state.team(&team).is_some_and(|found| {
                let merged_1 = found.item("1.1".parse().unwrap()).is_some_and(|item| {
                    matches!(
                        item.phase(),
                        ItemPhase::Done {
                            completion: Completion::Merged { .. }
                        }
                    )
                });
                let has_pr_2 = found
                    .item("2.1".parse().unwrap())
                    .is_some_and(|item| pull_of(item.phase()).is_some());
                merged_1 && has_pr_2
            })
        })
        .await;
    let to_lead = bus_messages_to(&rig, "inv-lead");
    rig.stop().await.unwrap();

    let found = state.team(&team).unwrap();
    let pr_1 = pull_of(found.item("1.1".parse().unwrap()).unwrap().phase()).unwrap();
    let pr_2 = pull_of(found.item("2.1".parse().unwrap()).unwrap().phase()).unwrap();
    assert_ne!(pr_1.number, pr_2.number, "each item must have its own pull request");
    assert_ne!(pr_1.branch, pr_2.branch);
    assert!(pr_1.branch.as_str().starts_with("agents/claude-1/"), "{}", pr_1.branch);
    assert!(pr_2.branch.as_str().starts_with("agents/claude-2/"), "{}", pr_2.branch);
    assert_eq!(rig.github.pulls().len(), 2);

    let finished_2_1 = to_lead
        .iter()
        .filter(|text| text.contains("reported DONE on item 2.1"))
        .count();
    assert!(
        finished_2_1 <= 1,
        "expected no MemberFinished resend for 2.1 after 1.1 merged, saw {finished_2_1}: {to_lead:#?}"
    );
}

// Rule: in the per-item mode, a coordinator ending with `DELIVERED: #<1.1's PR>` for 2.1 is refused with the per-item
// reason, and 2.1 stays `InProgress` until it completes its own pull request flow.
#[tokio::test]
async fn delivery_claim_is_refused_in_per_item_mode_and_item_keeps_its_own_pr_flow() {
    let mut rig = Rig::new(
        &[
            investigator("inv-lead", "sleep,done:DELIVERED: #1,sleep"),
            normal("claude-1", "work"),
            normal("claude-2", "script:per-item-m2"),
            investigator("inv-r1", APPROVING),
            investigator("inv-r2", APPROVING),
        ],
        5,
        true,
    )
    .await;
    let mut config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    writeln!(config, "publication = \"per-item\"").unwrap();
    std::fs::write(rig.home.config_file(), config).unwrap();

    let release_file = rig.home.root().join("release-m2");
    let script = format!(
        "set -eu\n\
         for _ in $(seq 1 300); do\n\
           if [ -f '{}' ]; then break; fi\n\
           sleep 0.1\n\
         done\n\
         echo 'item 2.1' > item-2-1.txt\n\
         git add item-2-1.txt\n\
         export GIT_AUTHOR_NAME=Fake GIT_AUTHOR_EMAIL=fake@example.com GIT_COMMITTER_NAME=Fake GIT_COMMITTER_EMAIL=fake@example.com\n\
         git -c commit.gpgsign=false commit -q -m 'Item 2.1'\n",
        release_file.display()
    );
    let scripts_dir = rig.home.root().join("fake-scripts");
    std::fs::create_dir_all(&scripts_dir).unwrap();
    std::fs::write(scripts_dir.join("per-item-m2.sh"), script).unwrap();
    rig.start().await;

    let (team, tasks) = rig
        .run(
            &["inv-lead", "claude-1", "claude-2"],
            PARALLEL,
            MergeMode::Autopilot,
            Some("inv-lead"),
        )
        .await;

    let after_refusal = rig
        .state_where("1.1 merged and coordinator delivery claim refused", |state| {
            state.team(&team).is_some_and(|found| {
                let merged_1 = found.item("1.1".parse().unwrap()).is_some_and(|item| {
                    matches!(
                        item.phase(),
                        ItemPhase::Done {
                            completion: Completion::Merged { .. }
                        }
                    )
                });
                let lead = found.find(&tasks[0]).unwrap().1;
                let lead_refused = lead.runs().len() >= 3
                    && lead
                        .runs()
                        .last()
                        .is_some_and(|run| matches!(run.state(), RunState::Ended { .. }));
                merged_1 && lead_refused
            })
        })
        .await;

    let refusal_prompt = rig.prompt(&tasks[0], 3).await;
    assert!(
        refusal_prompt.contains(PER_ITEM_REFUSAL),
        "expected per-item refusal reason in coordinator prompt: {refusal_prompt}"
    );
    let found_before = after_refusal.team(&team).unwrap();
    assert!(
        matches!(
            found_before.item("2.1".parse().unwrap()).unwrap().phase(),
            ItemPhase::InProgress { .. }
        ),
        "2.1 must stay InProgress after refused delivery claim: {:?}",
        found_before.item("2.1".parse().unwrap()).unwrap().phase()
    );
    let round_2 = found_before.round_of("2.1".parse().unwrap()).unwrap();
    assert_eq!(round_2.delivered_by(), None);

    // Now release claude-2 so 2.1 finishes and opens its own pull request.
    std::fs::write(&release_file, "go\n").unwrap();
    let final_state = rig
        .state_where("2.1 opens its own pull request", |state| {
            state.team(&team).is_some_and(|found| {
                found
                    .item("2.1".parse().unwrap())
                    .is_some_and(|item| pull_of(item.phase()).is_some())
            })
        })
        .await;
    rig.stop().await.unwrap();

    let found_after = final_state.team(&team).unwrap();
    let pr_1 = pull_of(found_after.item("1.1".parse().unwrap()).unwrap().phase()).unwrap();
    let pr_2 = pull_of(found_after.item("2.1".parse().unwrap()).unwrap().phase()).unwrap();
    assert_ne!(pr_1.number, pr_2.number);
    assert_ne!(pr_1.branch, pr_2.branch);
    assert!(pr_2.branch.as_str().starts_with("agents/claude-2/"), "{}", pr_2.branch);
    assert_eq!(rig.github.pulls().len(), 2);
}
