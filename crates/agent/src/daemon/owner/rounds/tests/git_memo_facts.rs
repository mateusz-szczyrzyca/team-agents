//! The daemon computes the merge base and the git facts of a round once per pair of commits: looking again and again at
//! a pull request whose head and base did not move runs neither `git merge-base` nor `git diff-tree`, and a new commit of
//! the lead is looked at anew.
//!
//! The looks are told apart in the history's outside calls: every look of the team reads the pull request from GitHub
//! (`get pull request`), and the calls are recorded in the order they were made.
use std::path::PathBuf;
use std::time::Duration;

use agent_core::config::Secrets;
use agent_core::ids::TeamId;
use agent_core::log::LogLevel;
use agent_core::state::{CommitId, MergeMode};
use agent_runtime::history::HistoryLayer;

use super::rig::{ONE, PATIENCE, Rig, investigator, normal};

/// The report of a first review that asks for one change.
const CHANGES: &str = "VERDICT: REQUEST_CHANGES\\nFINDINGS\\n1. [MAJOR] TDD-2 src/lib.rs:7 — missing regression → add it\\n   CHECK: read src/lib.rs:7";
/// The report of a first review that approves.
const APPROVE: &str = "VERDICT: APPROVE\\nSUMMARY: fine";
/// How many reads of the pull request a look of the team makes at least: one by the look of the autopilot, one by the
/// refresh of the descriptions.
const READS_PER_LOOK: usize = 2;
/// The looks watched at an unchanged head: looks 2 to 5.
const LOOKS: usize = 4;
/// The ref of the base branch, which a merge base may be computed with instead of the commit it names.
const BASE: &str = "refs/remotes/origin/main";

/// One outside call of the history: its row's ID, the tool, the operation and its arguments.
#[derive(Debug)]
struct Call {
    /// The row's ID: the order the calls were made in.
    id: i64,
    /// `git`, `github` or `agentbus`.
    tool: String,
    /// The operation, such as `merge-base`.
    operation: String,
    /// The arguments.
    args: Vec<String>,
}

impl Call {
    /// Whether this is a read of a pull request from GitHub: one at least in every look.
    fn reads_the_pull(&self) -> bool {
        self.tool == "github" && self.operation == "get pull request"
    }

    /// Whether this is git's `operation`.
    fn is_git(&self, operation: &str) -> bool {
        self.tool == "git" && self.operation == operation
    }

    /// The head of a `merge-base` of the base branch, named or resolved to its commit, and a commit; none for another
    /// call.
    fn merge_base_head(&self) -> Option<&str> {
        if !self.is_git("merge-base") {
            return None;
        }
        let is_commit = |text: &str| text.parse::<CommitId>().is_ok();
        match self.args.as_slice() {
            [.., operation, base, head]
                if operation == "merge-base" && (base == BASE || is_commit(base)) && is_commit(head) =>
            {
                Some(head)
            }
            _ => None,
        }
    }
}

/// The outside calls the history of `rig` has recorded, in the order they were made.
fn calls(rig: &Rig) -> Vec<Call> {
    let Ok(db) = rusqlite::Connection::open(rig.home.history_file()) else {
        return Vec::new();
    };
    let Ok(mut statement) = db.prepare("SELECT id, tool, operation, args FROM outside_calls ORDER BY id") else {
        return Vec::new();
    };
    statement
        .query_map([], |row| {
            let args: String = row.get(3)?;
            Ok(Call {
                id: row.get(0)?,
                tool: row.get(1)?,
                operation: row.get(2)?,
                args: serde_json::from_str(&args).unwrap(),
            })
        })
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap()
}

/// A reviewer whose run waits for the report the test gives it.
struct Held {
    /// The pipe its run reads the report from.
    pipe: PathBuf,
}

/// The `count` reviewers of `team` that wait for their report.
async fn held_reviews(rig: &Rig, team: &TeamId, count: usize) -> Vec<Held> {
    let deadline = std::time::Instant::now() + PATIENCE;
    loop {
        let state = rig.state();
        let mut held = Vec::new();
        for member in state.team(team).map_or(&[][..], |found| found.reviewers()) {
            let worktree = rig.worktree(member.task());
            let Ok(entries) = std::fs::read_dir(&worktree) else {
                continue;
            };
            for entry in entries {
                let name = entry.unwrap().file_name().into_string().unwrap();
                if let Some(n) = name.strip_prefix(".fake-review-ready-") {
                    held.push(Held {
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
async fn an_unchanged_pull_request_is_looked_at_without_merge_base_or_diff_tree() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work,fix-work-pushed"),
            investigator("inv-r1", "held-review,held-review"),
            investigator("inv-r2", "held-review,held-review"),
            investigator("inv-r3", "held-review,held-review"),
            investigator("inv-r4", "held-review,held-review"),
        ],
        5,
        false,
    )
    .await;
    let layer = HistoryLayer::deferred(LogLevel::Info, rig.history_test_clock(), Secrets::default());
    rig.start_with_log_layer(layer).await;
    let (team, _) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let first = held_reviews(&rig, &team, 2).await;
    rig.wait_for("the merge base of the head under review", || {
        calls(&rig).iter().any(|call| call.merge_base_head().is_some())
    })
    .await;

    // Look 1 is the one under way now; the watch starts at the second read of the pull request after it, when look 1 has
    // computed what it needed.
    let seen = calls(&rig).last().unwrap().id;
    let reads_after = |rig: &Rig| -> Vec<i64> {
        calls(rig)
            .iter()
            .filter(|call| call.id > seen && call.reads_the_pull())
            .map(|call| call.id)
            .collect()
    };
    let watched = READS_PER_LOOK * LOOKS + 2;
    rig.wait_for("four more looks at the unchanged pull request", || {
        reads_after(&rig).len() >= watched
    })
    .await;
    let reads = reads_after(&rig);
    let (from, to) = (reads[1], reads[watched - 1]);
    let recomputed: Vec<Call> = calls(&rig)
        .into_iter()
        .filter(|call| call.id > from && call.id < to)
        .filter(|call| call.is_git("merge-base") || call.is_git("diff-tree"))
        .collect();
    assert!(recomputed.is_empty(), "{recomputed:#?}");

    // A new commit of the lead is a new pair of commits: its merge base is computed.
    let old_head = calls(&rig)
        .iter()
        .find_map(|call| call.merge_base_head().map(str::to_owned))
        .unwrap();
    release(&first[0], CHANGES).await;
    release(&first[1], APPROVE).await;
    rig.wait_for("the merge base of the lead's new commit", || {
        calls(&rig)
            .iter()
            .any(|call| call.id > to && call.merge_base_head().is_some_and(|head| head != old_head))
    })
    .await;
    rig.stop().await.unwrap();
}
