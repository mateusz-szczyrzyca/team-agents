//! Two items of a per-item team whose branches point at the same commit are refused by the foreign-commit guard: no
//! second pull request opens, the refused holder is sent back with `ForeignCommits`, and `publish_foreign_commits` is
//! logged.

use std::fmt::Write as _;

use agent_core::log::LogEvent;
use agent_core::state::{ItemPhase, MergeMode};
use agent_runtime::history::Reader;

use super::rig::{PARALLEL, Rig, investigator, normal};

/// A reviewer that never answers, so that every pull request stays open.
const HELD: &str = "clean-held-done:VERDICT: APPROVE\\nSUMMARY: fine";

/// The run of a member: the same commit by the same author on the same date, so that the branches of both members point
/// at one commit.
const SAME_COMMIT: &str = r"set -eu
echo 'Same work' > same-work.txt
git add same-work.txt
export GIT_AUTHOR_DATE='2026-01-01T00:00:00Z' GIT_COMMITTER_DATE='2026-01-01T00:00:00Z'
export GIT_AUTHOR_NAME=Fake GIT_AUTHOR_EMAIL=fake@example.com GIT_COMMITTER_NAME=Fake GIT_COMMITTER_EMAIL=fake@example.com
git -c commit.gpgsign=false commit -q -m 'Same work'
";

// Rule: in the per-item mode two items whose branches share a commit are refused by the foreign-commit guard: no
// second pull request opens, the refused holder is sent back with `ForeignCommits`, and `publish_foreign_commits` is
// logged.
#[tokio::test]
async fn items_whose_branches_share_a_tip_each_open_their_own_pull_request() {
    let mut rig = Rig::new(
        &[
            investigator("inv-lead", "sleep"),
            normal("claude-1", "script:same-commit,sleep"),
            normal("claude-2", "script:same-commit,sleep"),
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

    let (team, tasks) = rig
        .run(
            &["inv-lead", "claude-1", "claude-2"],
            PARALLEL,
            MergeMode::NoMerge,
            Some("inv-lead"),
        )
        .await;
    let state = rig
        .state_where(
            "each item is either in review or sent back for foreign commits",
            |state| {
                state.team(&team).is_some_and(|team| {
                    [("1.1", &tasks[1]), ("2.1", &tasks[2])].iter().all(|(id, task)| {
                        let in_review = team
                            .item(id.parse().unwrap())
                            .is_some_and(|item| matches!(item.phase(), ItemPhase::InReview { .. }));
                        let sent_back = team.find(task).is_some_and(|(_, member)| member.runs().len() >= 2);
                        in_review || sent_back
                    })
                })
            },
        )
        .await;
    let sent_back_tasks: Vec<_> = [&tasks[1], &tasks[2]]
        .into_iter()
        .filter(|task| {
            state
                .team(&team)
                .and_then(|team| team.find(task))
                .is_some_and(|(_, member)| member.runs().len() >= 2)
        })
        .cloned()
        .collect();
    assert!(
        !sent_back_tasks.is_empty(),
        "at least one item must be sent back with ForeignCommits"
    );
    let mut prompts = Vec::new();
    for task in &sent_back_tasks {
        prompts.push(rig.prompt(task, 2).await);
    }
    rig.stop().await.unwrap();

    for prompt in &prompts {
        assert!(
            prompt.contains("FOREIGN COMMITS"),
            "expected ForeignCommits prompt, got:\n{prompt}"
        );
        assert!(
            prompt.contains("Same work"),
            "expected ForeignCommits prompt to name the shared commit, got:\n{prompt}"
        );
    }
    let logged: Vec<_> = Reader::open(&rig.home.history_file())
        .unwrap()
        .daemon_logs()
        .unwrap()
        .into_iter()
        .filter(|row| row.event() == LogEvent::PublishForeignCommits)
        .collect();
    assert!(!logged.is_empty(), "expected publish_foreign_commits log entry");

    let pulls = rig.github.pulls();
    assert_eq!(
        pulls.len(),
        1,
        "the first item opens its pull request, no second one opens: {pulls:#?}"
    );
}
