//! Publications whose branches share the same tip are folded into one pull request; a publication whose tip is the head
//! commit of an open PR branch of the team is dropped.

use agent_core::state::MergeMode;

use super::rig::{Rig, investigator, normal};

/// Two items: member item 1.1 and lead item (depends on 1, tier investigator) 2.1.
const TWO_ITEMS: &str = "\
Build the things.

1. First
[ ] 1.1 Member work

2. Second
Depends on: 1
[ ] 2.1 Lead work
Tier: investigator
";

/// A coordinator that integrates the member's work on the team branch, then makes its own item branch point at the same
/// commit so both publications share the same tip.
const SAME_TIP: &str = r#"set -eu
current=$(git symbolic-ref --short HEAD)
# The first run (integration round, team branch): merge the member's branch, then make the item branch (2.1) point at
# the same commit. The second run (item 2.1, item branch): do nothing new, just record the gate.
if [[ $current =~ -2\.1$ ]]; then
  # Item branch: already at the same tip as team branch (set by the first run).
  :
else
  # Team branch: integrate the member's work, then make the item branch point at the same commit.
  for other in $(git for-each-ref --format='%(refname:short)' 'refs/heads/agents/claude-1/*-1.1'); do
    git -c user.name=Fake -c user.email=fake@example.com -c commit.gpgsign=false merge --no-edit "$other"
  done
  # Make the lead's item branch point at the same tip as the team branch.
  item_branch=$(echo "$current" | sed 's/$/-2.1/')
  git branch -f "$item_branch" HEAD
fi
"#;

#[tokio::test]
async fn two_rounds_at_the_same_tip_produce_one_pr_on_the_team_branch() {
    let mut rig = Rig::new(
        &[
            investigator("inv-lead", "script:same-tip,script:same-tip"),
            normal("claude-1", "work"),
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
        .run(
            &["inv-lead", "claude-1"],
            TWO_ITEMS,
            MergeMode::Autopilot,
            Some("inv-lead"),
        )
        .await;

    // Wait until at least one pull request is created.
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
