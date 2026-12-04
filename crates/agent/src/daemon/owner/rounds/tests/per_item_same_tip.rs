//! Two items of a per-item team whose branches point at the same commit still get a pull request each: no item joins
//! the pull request of another.

use std::fmt::Write as _;

use agent_core::state::{ItemPhase, MergeMode};

use super::rig::{PARALLEL, Rig, investigator, normal};

/// A reviewer that never answers, so that every pull request stays open.
const HELD: &str = "clean-held-done:VERDICT: APPROVE\\nSUMMARY: fine";

/// The run of a member: the same commit by the same author on the same date, so that the branches of both members point
/// at one commit.
const SAME_COMMIT: &str = r#"set -eu
echo 'Same work' > same-work.txt
git add same-work.txt
export GIT_AUTHOR_DATE='2026-01-01T00:00:00Z' GIT_COMMITTER_DATE='2026-01-01T00:00:00Z'
export GIT_AUTHOR_NAME=Fake GIT_AUTHOR_EMAIL=fake@example.com GIT_COMMITTER_NAME=Fake GIT_COMMITTER_EMAIL=fake@example.com
git -c commit.gpgsign=false commit -q -m 'Same work'
"#;

// Rule: in the per-item mode two items whose branches share a tip are not folded into one pull request: each opens its
// own, on its holder's branch.
#[tokio::test]
async fn items_whose_branches_share_a_tip_each_open_their_own_pull_request() {
    let mut rig = Rig::new(
        &[
            investigator("inv-lead", "sleep"),
            normal("claude-1", "script:same-commit"),
            normal("claude-2", "script:same-commit"),
            investigator("inv-r1", HELD),
            investigator("inv-r2", HELD),
        ],
        5,
        true,
    )
    .await;
    let mut config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    writeln!(config, "publication = \"per-item\"").unwrap();
    std::fs::write(rig.home.config_file(), config).unwrap();
    let directory = rig.home.root().join("fake-scripts");
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(directory.join("same-commit.sh"), SAME_COMMIT).unwrap();
    rig.start().await;

    let (team, _tasks) = rig
        .run(
            &["inv-lead", "claude-1", "claude-2"],
            PARALLEL,
            MergeMode::NoMerge,
            Some("inv-lead"),
        )
        .await;
    rig.state_where("both items are in review", |state| {
        state.team(&team).is_some_and(|team| {
            ["1.1", "2.1"].iter().all(|id| {
                team.item(id.parse().unwrap())
                    .is_some_and(|item| matches!(item.phase(), ItemPhase::InReview { .. }))
            })
        })
    })
    .await;
    rig.stop().await.unwrap();

    let pulls = rig.github.pulls();
    assert_eq!(pulls.len(), 2, "{pulls:#?}");
    assert_ne!(pulls[0].head, pulls[1].head);
}
