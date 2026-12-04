//! Publications whose branches share the same tip are folded into one pull request; a publication whose tip is the head
//! commit of an open PR branch of the team is dropped.

use agent_core::log::LogEvent;
use agent_core::state::ItemPhase;
use agent_core::state::MergeMode;
use agent_core::status::TaskStatus;
use agent_runtime::history::Reader;

use super::fake_github::SLUG;
use super::rig::git;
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

/// A coordinator that puts different work on the team branch and the item branch so they differ by one commit.
const DIFFERENT_TIP: &str = r#"set -eu
current=$(git symbolic-ref --short HEAD)
if [[ $current =~ -2\.1$ ]]; then
  # Item branch: commit different work.
  echo 'Lead work' > lead-work.txt
  git add lead-work.txt
  git -c user.name=Fake -c user.email=fake@example.com -c commit.gpgsign=false commit -q -m 'Lead work'
else
  # Team branch: integrate the member's work normally.
  for other in $(git for-each-ref --format='%(refname:short)' 'refs/heads/agents/claude-1/*-1.1'); do
    git -c user.name=Fake -c user.email=fake@example.com -c commit.gpgsign=false merge --no-edit "$other"
  done
fi
"#;

#[tokio::test]
async fn two_rounds_at_different_tips_produce_two_prs() {
    let mut rig = Rig::new(
        &[
            investigator("inv-lead", "script:diff-tip,script:diff-tip"),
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
    std::fs::write(scripts.join("diff-tip.sh"), DIFFERENT_TIP).unwrap();
    rig.start().await;
    let (_id, tasks) = rig
        .run(
            &["inv-lead", "claude-1"],
            TWO_ITEMS,
            MergeMode::Autopilot,
            Some("inv-lead"),
        )
        .await;

    rig.wait_for("at least two pull requests are created", || {
        rig.github.pulls().len() >= 2
    })
    .await;

    rig.stop().await.unwrap();

    let pulls = rig.github.pulls();
    assert_eq!(pulls.len(), 2, "expected two pull requests, got {pulls:#?}");
    let task = &tasks[0];
    // One PR on the team branch for item 1.1, one on the item branch for item 2.1.
    let heads: Vec<&str> = pulls.iter().map(|p| p.head.as_str()).collect();
    assert!(
        heads.contains(&format!("agents/inv-lead/{task}").as_str()),
        "expected a PR on the team branch agents/inv-lead/{task}, got {heads:?}"
    );
    assert!(
        heads.contains(&format!("agents/inv-lead/{task}-2.1").as_str()),
        "expected a PR on the item branch agents/inv-lead/{task}-2.1, got {heads:?}"
    );
}

/// Two items that do not wait for each other: 1.1 is the member's, and 2.1 is the coordinator's, the only agent of its tier.
const INDEPENDENT_ITEMS: &str = "\
Build the things.

1. First
[ ] 1.1 Member work

2. Second
[ ] 2.1 Lead work
Tier: investigator
";

/// The run of the coordinator after the member delivered 1.1: it puts the member's work on the team branch and leaves the
/// branch of 2.1, which the worktree has out, where it started.
const JOIN_ON_TEAM_BRANCH: &str = r#"set -eu
item=$(git symbolic-ref --short HEAD)
member=$(git for-each-ref --format='%(refname:short)' 'refs/heads/agents/claude-1/*-1.1')
git switch -q -c "${item%-2.1}" "$member"
"#;

/// The run of the coordinator that is sent back for 2.1, which has no commit: it moves the branch of 2.1 to the tip of the
/// team branch, whose pull request is open.
const ITEM_AT_TEAM_TIP: &str = r#"set -eu
item=$(git symbolic-ref --short HEAD)
git merge -q --ff-only "${item%-2.1}"
"#;

// Rule (R2, R7): a branch whose tip is the tip of an open pull request of the team gets no pull request of its own, also when
// it is the only one to open, and the decision is logged once however often the daemon looks at the team.
#[tokio::test]
async fn an_item_at_the_tip_of_an_open_pull_request_is_not_published_and_is_logged_once() {
    // The reviewers are never released: 1.1 stays in review.
    let held = "clean-held-done:VERDICT: APPROVE\\nSUMMARY: fine";
    let mut rig = Rig::new(
        &[
            investigator("inv-lead", "sleep,script:join,script:same"),
            normal("claude-1", "work"),
            investigator("inv-r1", held),
            investigator("inv-r2", held),
        ],
        5,
        true,
    )
    .await;
    // The rows of decisions are written at `debug`.
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    std::fs::write(rig.home.config_file(), format!("{config}\n[log]\nlevel = \"debug\"\n")).unwrap();
    let scripts = rig.home.root().join("fake-scripts");
    std::fs::create_dir_all(&scripts).unwrap();
    std::fs::write(scripts.join("join.sh"), JOIN_ON_TEAM_BRANCH).unwrap();
    std::fs::write(scripts.join("same.sh"), ITEM_AT_TEAM_TIP).unwrap();
    rig.start().await;
    let (id, tasks) = rig
        .run(
            &["inv-lead", "claude-1"],
            INDEPENDENT_ITEMS,
            MergeMode::Autopilot,
            Some("inv-lead"),
        )
        .await;
    let task = &tasks[0];
    let team_branch = format!("agents/inv-lead/{task}");
    let item_branch = format!("{team_branch}-2.1");

    // The third run of the coordinator has ended: 2.1 is ready to be published while 1.1 is in review.
    let state = rig
        .state_where("the coordinator to have finished 2.1", |state| {
            state
                .find_task(task)
                .is_some_and(|found| found.member.status() == TaskStatus::Waiting && found.member.runs().len() == 3)
        })
        .await;
    let lead = rig.worktree(task);
    assert_eq!(
        git(&lead, &["rev-parse", &item_branch]),
        git(&lead, &["rev-parse", &team_branch])
    );
    let phase = |item: &str| state.team(&id).unwrap().item(item.parse().unwrap()).unwrap().phase();
    assert!(
        matches!(phase("1.1"), ItemPhase::InReview { pr, .. } if pr.branch.as_str() == team_branch),
        "{:?}",
        phase("1.1")
    );

    // A look reads the open pull request once or twice before it publishes, so the seventh read comes after three whole looks.
    let pull = format!("/repos/{SLUG}/pulls/1");
    let reads = rig.github.calls("GET", &pull).len();
    rig.wait_for("three looks at the team", || {
        rig.github.calls("GET", &pull).len() >= reads + 7
    })
    .await;
    rig.stop().await.unwrap();

    let opened: Vec<String> = rig
        .github
        .calls("POST", &format!("/repos/{SLUG}/pulls"))
        .iter()
        .map(|call| call.json()["head"].as_str().unwrap().to_owned())
        .collect();
    let dropped: Vec<_> = Reader::open(&rig.home.history_file())
        .unwrap()
        .daemon_logs()
        .unwrap()
        .into_iter()
        .filter(|row| {
            row.event() == LogEvent::DecisionTaken
                && row.fields().get("decision").and_then(|value| value.as_str()) == Some("publish")
                && row.fields()["result"]
                    .to_string()
                    .contains("same tip as another branch")
        })
        .collect();
    assert_eq!(opened, [team_branch], "rows of the decision: {dropped:#?}");
    assert_eq!(dropped.len(), 1, "{dropped:#?}");
    let input = dropped[0].fields()["input"].to_string();
    assert!(input.contains("items=2.1"), "{input}");
}

// Rule (R3): a look at a moved publication tip re-arms its earlier same-tip decision.
#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "the end-to-end fixture moves the item tip away and back between looks and asserts both decision rows"
)]
async fn a_same_tip_publication_is_logged_again_after_its_tip_moves_away_and_back() {
    // The reviewers are never released: 1.1 stays in review.
    let held = "clean-held-done:VERDICT: APPROVE\\nSUMMARY: fine";
    let mut rig = Rig::new(
        &[
            investigator("inv-lead", "sleep,script:join,script:same,script:return"),
            normal("claude-1", "work"),
            investigator("inv-r1", held),
            investigator("inv-r2", held),
        ],
        5,
        true,
    )
    .await;
    // The rows of decisions are written at `debug`.
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    std::fs::write(rig.home.config_file(), format!("{config}\n[log]\nlevel = \"debug\"\n")).unwrap();
    let scripts = rig.home.root().join("fake-scripts");
    std::fs::create_dir_all(&scripts).unwrap();
    std::fs::write(scripts.join("join.sh"), JOIN_ON_TEAM_BRANCH).unwrap();
    std::fs::write(scripts.join("same.sh"), ITEM_AT_TEAM_TIP).unwrap();
    // After the owner observes the changed item tip, it sends the lead back to its ungated branch.
    std::fs::write(
        scripts.join("return.sh"),
        r#"set -eu
item=$(git symbolic-ref --short HEAD)
git reset -q --hard "${item%-2.1}"
"#,
    )
    .unwrap();
    rig.start().await;
    let (id, tasks) = rig
        .run(
            &["inv-lead", "claude-1"],
            INDEPENDENT_ITEMS,
            MergeMode::Autopilot,
            Some("inv-lead"),
        )
        .await;
    let task = &tasks[0];
    let team_branch = format!("agents/inv-lead/{task}");
    let item_branch = format!("{team_branch}-2.1");

    // The third run of the coordinator has ended: 2.1 is ready to be published while 1.1 is in review.
    let state = rig
        .state_where("the coordinator to have finished 2.1", |state| {
            state
                .find_task(task)
                .is_some_and(|found| found.member.status() == TaskStatus::Waiting && found.member.runs().len() == 3)
        })
        .await;
    let lead = rig.worktree(task);
    assert_eq!(
        git(&lead, &["rev-parse", &item_branch]),
        git(&lead, &["rev-parse", &team_branch])
    );
    let phase = |item: &str| state.team(&id).unwrap().item(item.parse().unwrap()).unwrap().phase();
    assert!(
        matches!(phase("1.1"), ItemPhase::InReview { pr, .. } if pr.branch.as_str() == team_branch),
        "{:?}",
        phase("1.1")
    );

    let dropped_rows = || {
        Reader::open(&rig.home.history_file())
            .unwrap()
            .daemon_logs()
            .unwrap()
            .into_iter()
            .filter(|row| {
                row.event() == LogEvent::DecisionTaken
                    && row.fields().get("decision").and_then(|value| value.as_str()) == Some("publish")
                    && row.fields()["result"]
                        .to_string()
                        .contains("same tip as another branch")
            })
            .collect::<Vec<_>>()
    };
    rig.wait_for("the first same-tip decision row", || !dropped_rows().is_empty())
        .await;
    assert_eq!(dropped_rows().len(), 1);

    // Move the idle lead off the item branch, then advance that branch alone. With no gate for its new tip,
    // the owner must read that tip and send the lead back before the fourth script restores the team tip.
    // Merely changing to a never-seen shared tip would already log: the regression is retaining the old tip
    // after a look at this publication no longer reads it.
    let original_tip = git(&lead, &["rev-parse", &item_branch]);
    git(&lead, &["switch", "-q", &team_branch]);
    let tree = git(&lead, &["rev-parse", &format!("{item_branch}^{{tree}}")]);
    let moved_tip = git(
        &lead,
        &[
            "-c",
            "user.name=Fake",
            "-c",
            "user.email=fake@example.com",
            "-c",
            "commit.gpgsign=false",
            "commit-tree",
            &tree,
            "-p",
            &original_tip,
            "-m",
            "Advance the item before returning to the team tip",
        ],
    );
    assert_ne!(moved_tip, original_tip);
    git(
        &lead,
        &[
            "update-ref",
            &format!("refs/heads/{item_branch}"),
            &moved_tip,
            &original_tip,
        ],
    );
    rig.state_where("the coordinator to have restored the shared tip", |state| {
        state
            .find_task(task)
            .is_some_and(|found| found.member.status() == TaskStatus::Waiting && found.member.runs().len() == 4)
    })
    .await;
    assert_eq!(git(&lead, &["rev-parse", &item_branch]), original_tip);
    rig.wait_for("the owner to have observed the moved item tip", || {
        Reader::open(&rig.home.history_file())
            .unwrap()
            .daemon_logs()
            .unwrap()
            .iter()
            .any(|row| {
                row.event() == LogEvent::PublishOffBranch
                    && row.fields().get("tip").and_then(|value| value.as_str()) == Some(moved_tip.as_str())
            })
    })
    .await;

    // A look reads the open pull request once or twice before it publishes, so the seventh read comes after three whole looks.
    let pull = format!("/repos/{SLUG}/pulls/1");
    let reads = rig.github.calls("GET", &pull).len();
    rig.wait_for("three looks at the team", || {
        rig.github.calls("GET", &pull).len() >= reads + 7
    })
    .await;
    rig.stop().await.unwrap();

    let opened: Vec<String> = rig
        .github
        .calls("POST", &format!("/repos/{SLUG}/pulls"))
        .iter()
        .map(|call| call.json()["head"].as_str().unwrap().to_owned())
        .collect();
    let dropped: Vec<_> = Reader::open(&rig.home.history_file())
        .unwrap()
        .daemon_logs()
        .unwrap()
        .into_iter()
        .filter(|row| {
            row.event() == LogEvent::DecisionTaken
                && row.fields().get("decision").and_then(|value| value.as_str()) == Some("publish")
                && row.fields()["result"]
                    .to_string()
                    .contains("same tip as another branch")
        })
        .collect();
    assert_eq!(opened, [team_branch], "rows of the decision: {dropped:#?}");
    assert_eq!(
        dropped.len(),
        2,
        "the second same-tip publish row is missing: {dropped:#?}"
    );
    let input = dropped[0].fields()["input"].to_string();
    assert!(input.contains("items=2.1"), "{input}");
}
