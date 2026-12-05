//! The fix pass of a `PerItem` item's open pull request is checked for foreign commits too: a fix that merges a branch
//! other than `origin/<base>` is not pushed onto the open pull request, and the holder is sent back with the
//! `ForeignCommits` text.

use std::fmt::Write as _;
use std::path::Path;
use std::process::Command;

use agent_core::log::LogEvent;
use agent_core::state::{ItemPhase, MergeMode};
use agent_runtime::history::Reader;

use super::rig::{ONE, PARALLEL, Rig, investigator, normal};

/// A reviewer that approves.
const APPROVING: &str = "verify:VERDICT: APPROVE\\nSUMMARY: fine";

/// A reviewer that asks for a change the first time and approves afterwards.
const CHANGES_ONCE: &str = "verify:VERDICT: REQUEST_CHANGES\\nFINDINGS\\n1. [MAJOR] TDD-2 src/lib.rs:7 — the case is untested → add coverage\\n   CHECK: read src/lib.rs:7,verify:VERDICT: APPROVE\\nSUMMARY: fixed";

/// The fix of the member: a commit of its own, then a merge of a side branch made from `origin/main` — a merge of
/// something other than the base. `--no-verify` skips the commit guard, as an agent could.
const MERGE_SIDE: &str = r"set -eu
current=$(git symbolic-ref --short HEAD)
echo fix > fix-own.txt
git add fix-own.txt
git -c user.name=Fake -c user.email=fake@example.com -c commit.gpgsign=false commit -q --no-verify -m 'Own fix'
git switch -q -c side-work origin/main
echo side > side.txt
git add side.txt
git -c user.name=Fake -c user.email=fake@example.com -c commit.gpgsign=false commit -q --no-verify -m 'Side work'
git switch -q $current
git -c user.name=Fake -c user.email=fake@example.com -c commit.gpgsign=false merge -q --no-ff --no-verify --no-edit -m 'Merge side work' side-work
";

/// The fix of the member, pushed by the member itself and not by the harness: a commit made from `origin/main` becomes
/// the tip of the other item's branch, and the member's branch is rebased onto it and force-pushed to `origin`, so that
/// GitHub carries the foreign commit before the member reports DONE.
const PUSH_FOREIGN: &str = r#"set -eu
other=$(git for-each-ref --format='%(refname)' 'refs/heads/agents/claude-2/*' | head -n 1)
test -n "$other"
tree=$(git rev-parse 'origin/main^{tree}')
foreign=$(printf 'Foreign work\n' | git -c user.name=Fake -c user.email=fake@example.com -c commit.gpgsign=false commit-tree $tree -p origin/main)
git update-ref $other $foreign
git -c user.name=Fake -c user.email=fake@example.com -c core.hooksPath=/dev/null rebase -q --onto $foreign origin/main
git push -q --force-with-lease origin HEAD
"#;

/// The subject of the commit that `branch` of the remote `origin` points at, read from the checkout `worktree`.
fn remote_subject(worktree: &Path, branch: &str) -> String {
    let listed = Command::new("git")
        .args(["ls-remote", "origin", &format!("refs/heads/{branch}")])
        .current_dir(worktree)
        .output()
        .unwrap();
    assert!(listed.status.success());
    let listed = String::from_utf8(listed.stdout).unwrap();
    let head = listed.split_whitespace().next().unwrap().to_owned();
    let subject = Command::new("git")
        .args(["log", "-1", "--format=%s", &head])
        .current_dir(worktree)
        .output()
        .unwrap();
    assert!(subject.status.success());
    String::from_utf8(subject.stdout).unwrap().trim().to_owned()
}

// Rule: a fix pass of a per-item pull request whose fix merges anything but the base is not pushed; the holder gets the
// ForeignCommits text naming the merge, and publish_foreign_commits is logged.
#[tokio::test]
async fn a_fix_pass_that_merges_anything_but_the_base_is_not_pushed_onto_the_open_pull_request() {
    let mut rig = Rig::new(
        &[
            investigator("inv-lead", "sleep"),
            normal("claude-1", "work,fix-script:merge-side,sleep"),
            investigator("inv-r1", CHANGES_ONCE),
            investigator("inv-r2", APPROVING),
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
    std::fs::write(directory.join("merge-side.sh"), MERGE_SIDE).unwrap();
    rig.start().await;
    let (_, tasks) = rig
        .run(&["inv-lead", "claude-1"], ONE, MergeMode::Autopilot, Some("inv-lead"))
        .await;

    let prompt = rig.prompt(&tasks[1], 3).await;
    let state = rig
        .item_where("1.1", "still on the pull request it had before the fix", |phase| {
            matches!(phase, ItemPhase::Fixing { .. })
        })
        .await;
    rig.stop().await.unwrap();

    assert!(prompt.contains("FOREIGN COMMITS"), "{prompt}");
    assert!(prompt.contains("Merge side work"), "{prompt}");
    let progress = state.teams().first().unwrap();
    let ItemPhase::Fixing { pr, .. } = progress.item("1.1".parse().unwrap()).unwrap().phase() else {
        panic!("1.1 is not being fixed")
    };
    assert_eq!(
        remote_subject(&rig.worktree(&tasks[1]), pr.branch.as_str()),
        "Work of run 1 of claude-1"
    );
    let logged: Vec<_> = Reader::open(&rig.home.history_file())
        .unwrap()
        .daemon_logs()
        .unwrap()
        .into_iter()
        .filter(|row| row.event() == LogEvent::PublishForeignCommits)
        .collect();
    assert_eq!(logged.len(), 1, "{logged:#?}");
    assert_eq!(
        logged[0].fields().get("merges").and_then(serde_json::Value::as_u64),
        Some(1)
    );
}

// Rule: in a fix pass only the head the harness put in review counts as checked; a fix the member pushed to GitHub
// itself, built on another item's commit, is refused like any other foreign commit (finding 11 of PR #598).
#[tokio::test]
async fn a_fix_the_member_pushed_itself_onto_another_items_commit_is_still_refused() {
    let mut rig = Rig::new(
        &[
            investigator("inv-lead", "sleep"),
            normal("claude-1", "work,fix-script:push-foreign,sleep"),
            normal("claude-2", "sleep"),
            investigator("inv-r1", CHANGES_ONCE),
            investigator("inv-r2", APPROVING),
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
    std::fs::write(directory.join("push-foreign.sh"), PUSH_FOREIGN).unwrap();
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
        .state_where("1.1 approved, or its holder sent back after the fix", |state| {
            state.team(&team).is_some_and(|team| {
                team.item("1.1".parse().unwrap())
                    .is_some_and(|item| matches!(item.phase(), ItemPhase::Approved { .. }))
                    || team.find(&tasks[1]).is_some_and(|(_, member)| member.runs().len() >= 3)
            })
        })
        .await;
    rig.stop().await.unwrap();

    let phase = state
        .team(&team)
        .unwrap()
        .item("1.1".parse().unwrap())
        .unwrap()
        .phase()
        .clone();
    assert!(!matches!(phase, ItemPhase::Approved { .. }), "{phase:?}");
    let logged: Vec<_> = Reader::open(&rig.home.history_file())
        .unwrap()
        .daemon_logs()
        .unwrap()
        .into_iter()
        .filter(|row| row.event() == LogEvent::PublishForeignCommits)
        .collect();
    assert_eq!(logged.len(), 1, "{logged:#?}");
    assert_eq!(
        logged[0].fields().get("from_items").and_then(serde_json::Value::as_u64),
        Some(1)
    );
}
