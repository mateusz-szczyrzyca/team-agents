//! Publications whose branches share the same tip are folded into one pull request; a publication whose tip is the head
//! commit of an open PR branch of the team is dropped.

use agent_core::state::MergeMode;

use super::rig::{Rig, investigator};

/// Two items, both held by the coordinator as its own tasks.
const TWO_ITEMS: &str = "Build the things.\n\n1. First\n[ ] 1.1 First item\n\n2. Second\n[ ] 2.1 Second item\n";

/// A coordinator that commits work on the item branch, makes the team branch point there too, and then the second run
/// (on the team branch) records the gate without new changes so both branches share the same tip.
const SAME_TIP: &str = r#"set -eu
current=$(git symbolic-ref --short HEAD)
# The item branch is `agents/<lead>/<task>-<item>`, the team branch is `agents/<lead>/<task>`.
if [[ $current =~ -1\.1$ ]]; then
  # Item 1.1: commit the work, then make the team branch point at the same tip.
  echo 'Work' > work.txt
  git add work.txt
  git -c user.name=Fake -c user.email=fake@example.com -c commit.gpgsign=false commit -q -m 'Same work'
  # The team branch is the item branch without the `-<item>` suffix.
  team=$(echo "$current" | sed 's/-1\.1$//')
  git branch -f "$team" HEAD
fi
"#;

#[tokio::test]
async fn two_rounds_at_the_same_tip_produce_one_pr_on_the_team_branch() {
    let mut rig = Rig::new(
        &[
            investigator("inv-lead", "script:same-tip,script:same-tip"),
            investigator("inv-r1", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-r2", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        5,
        true,
    )
    .await;
    let scripts = rig.home.root().join("fake-scripts");
    std::fs::create_dir_all(&scripts).unwrap();
    std::fs::write(scripts.join("same-tip.sh"), SAME_TIP).unwrap();
    rig.start().await;
    let (_id, tasks) = rig
        .run(&["inv-lead"], TWO_ITEMS, MergeMode::Autopilot, Some("inv-lead"))
        .await;

    // Wait until at least one pull request is created (publication happened).
    rig.wait_for("a pull request is created", || !rig.github.pulls().is_empty())
        .await;

    rig.stop().await.unwrap();

    let pulls = rig.github.pulls();
    // After the same-tip fold: exactly one PR, on the team branch, with both items.
    assert_eq!(pulls.len(), 1, "expected one pull request, got {pulls:#?}");
    let task = &tasks[0];
    assert_eq!(
        pulls[0].head,
        format!("agents/inv-lead/{task}"),
        "expected the PR to be on the team branch"
    );
}
