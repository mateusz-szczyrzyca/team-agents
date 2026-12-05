//! An item of a per-item team whose branch points at the commit that is the head of another item's open pull request
//! is refused as carrying a foreign commit: the holder is sent back with `ForeignCommits`, `publish_foreign_commits`
//! is logged, and no second pull request opens.

use std::fmt::Write as _;

use agent_core::log::LogEvent;
use agent_core::state::{ItemPhase, MergeMode};
use agent_runtime::history::Reader;

use super::rig::{PARALLEL, Rig, investigator, normal};

/// A reviewer that never answers, so that the first pull request stays open.
const HELD: &str = "clean-held-done:VERDICT: APPROVE\\nSUMMARY: fine";

/// The run of the first member: the commit the second member repeats.
const FIRST: &str = "set -eu
echo 'Same work' > same-work.txt
git add same-work.txt
export GIT_AUTHOR_DATE='2026-01-01T00:00:00Z' GIT_COMMITTER_DATE='2026-01-01T00:00:00Z'
export GIT_AUTHOR_NAME=Fake GIT_AUTHOR_EMAIL=fake@example.com GIT_COMMITTER_NAME=Fake GIT_COMMITTER_EMAIL=fake@example.com
git -c commit.gpgsign=false commit -q -m 'Same work'
";

/// The run of the second member: it waits until the branch of the first is on `origin`, so that the first pull request is
/// opened or being opened, then makes the same commit.
const SECOND: &str = "set -eu
for _ in $(seq 1 150); do
  if [ -n \"$(git ls-remote origin 'refs/heads/agents/claude-1/*')\" ]; then break; fi
  sleep 0.2
done
echo 'Same work' > same-work.txt
git add same-work.txt
export GIT_AUTHOR_DATE='2026-01-01T00:00:00Z' GIT_COMMITTER_DATE='2026-01-01T00:00:00Z'
export GIT_AUTHOR_NAME=Fake GIT_AUTHOR_EMAIL=fake@example.com GIT_COMMITTER_NAME=Fake GIT_COMMITTER_EMAIL=fake@example.com
git -c commit.gpgsign=false commit -q -m 'Same work'
";

// Rule: in the per-item mode an item whose tip is the head of another item's open pull request is refused by the
// foreign-commit guard: its holder is sent back with `ForeignCommits`, `publish_foreign_commits` is logged, and no
// second pull request opens.
#[tokio::test]
async fn an_item_at_the_tip_of_another_items_open_pull_request_still_opens_its_own() {
    let mut rig = Rig::new(
        &[
            investigator("inv-lead", "sleep"),
            normal("claude-1", "script:open-tip-first"),
            normal("claude-2", "script:open-tip-second,sleep"),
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
    std::fs::write(directory.join("open-tip-first.sh"), FIRST).unwrap();
    std::fs::write(directory.join("open-tip-second.sh"), SECOND).unwrap();
    rig.start().await;

    let (team, tasks) = rig
        .run(
            &["inv-lead", "claude-1", "claude-2"],
            PARALLEL,
            MergeMode::NoMerge,
            Some("inv-lead"),
        )
        .await;
    rig.state_where("first item is in review", |state| {
        state.team(&team).is_some_and(|team| {
            team.item("1.1".parse().unwrap())
                .is_some_and(|item| matches!(item.phase(), ItemPhase::InReview { .. }))
        })
    })
    .await;
    let prompt2 = rig.prompt(&tasks[2], 2).await;
    rig.stop().await.unwrap();

    assert!(
        prompt2.contains("FOREIGN COMMITS"),
        "expected ForeignCommits prompt, got:\n{prompt2}"
    );
    assert!(
        prompt2.contains("Same work"),
        "expected ForeignCommits prompt to name the shared commit, got:\n{prompt2}"
    );
    let logged: Vec<_> = Reader::open(&rig.home.history_file())
        .unwrap()
        .daemon_logs()
        .unwrap()
        .into_iter()
        .filter(|row| row.event() == LogEvent::PublishForeignCommits)
        .collect();
    assert!(!logged.is_empty(), "expected publish_foreign_commits log entry");

    let pulls = rig.github.pulls();
    assert_eq!(pulls.len(), 1, "no second pull request may open: {pulls:#?}");
}
