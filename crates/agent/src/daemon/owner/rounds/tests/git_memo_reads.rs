//! A look at a pull request whose head and base did not move starts no git process for what depends on the commits
//! alone — the pull request's size, the origin URL and the listing of the files — and a new commit is read again.
use std::path::PathBuf;
use std::time::Duration;

use agent_core::ids::{TaskId, TeamId};
use agent_core::state::MergeMode;

use super::fake_github::SLUG;
use super::rig::{ONE, PATIENCE, Rig, investigator, normal};

/// The report of a first review that asks for one change.
const CHANGES: &str = "VERDICT: REQUEST_CHANGES\\nFINDINGS\\n1. [MAJOR] TDD-2 src/lib.rs:7 — missing regression → add it\\n   CHECK: read src/lib.rs:7";
/// The report of a first review that approves.
const APPROVE: &str = "VERDICT: APPROVE\\nSUMMARY: fine";
/// How many looks at the pull request are waited for before a count of git calls is read, so that the writer of the
/// history has recorded the calls of the looks before.
const SETTLED_LOOKS: usize = 3;
/// How many looks the unchanged pull request is watched for.
const WATCHED_LOOKS: usize = 5;

/// How often the git calls of the daemon that the memo is meant to save were recorded so far.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Reads {
    /// Calls of `git remote get-url origin`.
    origin_url: usize,
    /// Calls of `git ls-tree` that list a whole tree (`--full-tree`).
    tree_listings: usize,
    /// Calls of `git diff` that count the pull request's size (`-U100000`).
    size_diffs: usize,
}

/// The git calls the history recorded so far, counted by kind.
fn reads(rig: &Rig) -> Reads {
    let db = rusqlite::Connection::open_with_flags(rig.home.history_file(), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .unwrap();
    let mut statement = db
        .prepare("SELECT operation, args FROM outside_calls WHERE tool = 'git' ORDER BY id")
        .unwrap();
    let rows = statement
        .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))
        .unwrap();
    let mut found = Reads {
        origin_url: 0,
        tree_listings: 0,
        size_diffs: 0,
    };
    for row in rows {
        let (operation, args) = row.unwrap();
        let args: Vec<String> = serde_json::from_str(&args).unwrap();
        match operation.as_str() {
            "origin url" => found.origin_url += 1,
            "ls-tree" if args.iter().any(|arg| arg == "--full-tree") => found.tree_listings += 1,
            "diff" if args.iter().any(|arg| arg == "-U100000") => found.size_diffs += 1,
            _ => {}
        }
    }
    found
}

/// Waits until the daemon has read the pull request `looks` more times, one read for each look at it.
async fn looks(rig: &Rig, looks: usize) {
    let pull_path = format!("/repos/{SLUG}/pulls/1");
    let before = rig.github.calls("GET", &pull_path).len();
    rig.wait_for("further looks at the pull request", || {
        rig.github.calls("GET", &pull_path).len() >= before + looks
    })
    .await;
}

/// A rig of one lead acting `lead` and four investigators whose reviews the test gives one by one.
async fn held_rig(lead: &'static str) -> Rig {
    Rig::new(
        &[
            normal("claude-1", lead),
            investigator("inv-r1", "held-review,held-review"),
            investigator("inv-r2", "held-review,held-review"),
            investigator("inv-r3", "held-review,held-review"),
            investigator("inv-r4", "held-review,held-review"),
        ],
        5,
        false,
    )
    .await
}

/// A reviewer whose run waits for the report the test gives it.
struct Held {
    /// The reviewer's task.
    task: TaskId,
    /// The pipe its run reads the report from.
    pipe: PathBuf,
}

/// The `count` reviewers of `team` that wait for their report and are not among `before`.
async fn held_reviews(rig: &Rig, team: &TeamId, before: &[TaskId], count: usize) -> Vec<Held> {
    let deadline = std::time::Instant::now() + PATIENCE;
    loop {
        let state = rig.state();
        let mut held = Vec::new();
        for member in state.team(team).map_or(&[][..], |found| found.reviewers()) {
            if before.contains(member.task()) {
                continue;
            }
            let worktree = rig.worktree(member.task());
            let Ok(entries) = std::fs::read_dir(&worktree) else {
                continue;
            };
            for entry in entries {
                let name = entry.unwrap().file_name().into_string().unwrap();
                if let Some(n) = name.strip_prefix(".fake-review-ready-") {
                    held.push(Held {
                        task: member.task().clone(),
                        pipe: worktree.join(format!(".fake-review-result-{n}")),
                    });
                }
            }
        }
        if held.len() >= count {
            return held;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for {count} held reviews"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Gives `held` its report `report`, one line with `\n` for the line breaks.
async fn release(held: &Held, report: &'static str) {
    let pipe = held.pipe.clone();
    tokio::task::spawn_blocking(move || std::fs::write(pipe, format!("{report}\n")))
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn looks_at_an_unchanged_pull_request_read_its_size_origin_and_files_no_more() {
    let mut rig = held_rig("work,sleep").await;
    rig.start().await;
    let (team, _) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    held_reviews(&rig, &team, &[], 2).await;

    looks(&rig, SETTLED_LOOKS).await;
    let settled = reads(&rig);
    looks(&rig, WATCHED_LOOKS).await;
    let watched = reads(&rig);
    rig.stop().await.unwrap();

    assert_eq!(watched, settled);
}

#[tokio::test]
async fn a_new_commit_of_the_pull_request_is_read_again_but_not_its_origin() {
    let mut rig = held_rig("work,fix-work-pushed").await;
    rig.start().await;
    let (team, _) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let first = held_reviews(&rig, &team, &[], 2).await;
    looks(&rig, SETTLED_LOOKS).await;
    let before = reads(&rig);

    release(&first[0], CHANGES).await;
    release(&first[1], APPROVE).await;
    let first: Vec<TaskId> = first.into_iter().map(|held| held.task).collect();
    held_reviews(&rig, &team, &first, 2).await;
    looks(&rig, SETTLED_LOOKS).await;
    let after = reads(&rig);
    rig.stop().await.unwrap();

    assert!(after.size_diffs > before.size_diffs, "{before:?} {after:?}");
    assert!(after.tree_listings > before.tree_listings, "{before:?} {after:?}");
    assert_eq!(after.origin_url, before.origin_url, "{before:?} {after:?}");
}
