//! In a per-item team the description of a pull request is the publisher's: the holder of the item writes it, and the
//! coordinator, which publishes nothing, contributes nothing to it.

use std::path::Path;

use agent_core::ids::TeamId;
use agent_core::state::{ItemPhase, ItemProgress, MergeMode, State};

use super::rig::{PARALLEL, Rig, investigator, normal};

/// A reviewer that approves.
const APPROVING: &str = "verify:VERDICT: APPROVE\\nSUMMARY: fine";

/// The text the holder of item 1.1 writes to its description file.
const HOLDER_TEXT: &str = "Holder contribution for item 1.1";

/// The pull request branch of item `id` of `team` in `state`, once it is in review.
fn review_branch(state: &State, team: &TeamId, id: &str) -> String {
    let progress: &ItemProgress = state.team(team).unwrap().item(id.parse().unwrap()).unwrap();
    let ItemPhase::InReview { pr, .. } = progress.phase() else {
        panic!("item {id} is not in review: {:?}", progress.phase())
    };
    pr.branch.to_string()
}

/// Installs a fake action of the holder: it writes the description file of item 1.1 into the task's directory under
/// `home`, commits one file of its own and ends with the gate passed.
fn holder_script(home: &Path) {
    let scripts = home.join("fake-scripts");
    std::fs::create_dir_all(&scripts).unwrap();
    let text = format!(
        "set -eu\ntask_dir='{}/tasks/'\"$(basename \"$PWD\")\"\nprintf '{HOLDER_TEXT}\\n' > \"$task_dir/description-1.1.md\"\nprintf 'held\\n' > holder.txt\ngit add holder.txt\ngit -c user.name=Fake -c user.email=fake@example.com -c commit.gpgsign=false commit -q -m 'Do the held item'\n",
        home.display()
    );
    std::fs::write(scripts.join("holder.sh"), text).unwrap();
}

// Rule: the description of the pull request of an item in a per-item team is read from the item's holder, not from the
// coordinator: the holder's text reaches the pull request of its item.
#[tokio::test]
async fn the_holder_description_reaches_its_own_pull_request() {
    let mut rig = Rig::new(
        &[
            investigator("inv-lead", "sleep"),
            normal("claude-1", "script:holder"),
            normal("claude-2", "work"),
            investigator("inv-r1", APPROVING),
            investigator("inv-r2", APPROVING),
        ],
        5,
        true,
    )
    .await;
    holder_script(rig.home.root());
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    std::fs::write(rig.home.config_file(), format!("{config}publication = \"per-item\"\n")).unwrap();
    rig.start().await;

    let (team, _) = rig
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
    rig.stop().await.unwrap();

    let first = review_branch(&state, &team, "1.1");
    let pulls = rig.github.pulls();
    let of_first = pulls
        .iter()
        .find(|pull| pull.head == first)
        .unwrap_or_else(|| panic!("no pull request on {first}: {pulls:#?}"));
    assert!(
        of_first.body.contains(HOLDER_TEXT),
        "the holder's description is missing from the pull request: {}",
        of_first.body
    );
}
