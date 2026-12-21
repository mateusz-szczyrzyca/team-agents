//! The decision of a `board_done`: one row per state of the worktree and of the recorded gate.
use super::*;
use crate::state::{GateOutcome, GateResult};

const HEAD: &str = "26b65de7e4076596768ca96b48a7f94799c93874";
const OTHER: &str = "0123456789abcdef0123456789abcdef01234567";

fn head(text: &str) -> CommitId {
    text.parse().unwrap()
}

fn out(text: &str, tree: GateTree) -> Worktree {
    Worktree::Out { head: head(text), tree }
}

fn record(text: &str, tree: GateTree, outcome: GateOutcome) -> GateRecord {
    GateRecord {
        tree,
        result: GateResult {
            head: head(text),
            finished_at: "2026-11-29T09:30:00Z".parse().unwrap(),
            outcome,
            log: "/home/u/agents/tasks/task-1/gate-1.log".parse().unwrap(),
            check: None,
        },
    }
}

fn failed() -> GateOutcome {
    GateOutcome::Failed {
        exit_code: std::num::NonZeroI32::new(2).unwrap(),
    }
}

#[test]
fn board_done_verdict_table() {
    let passed = record(HEAD, GateTree::Clean, GateOutcome::Passed);
    let no = |text: &str| Verdict::No { head: head(text) };
    let rows: Vec<(&str, Worktree, Option<GateRecord>, Verdict)> = vec![
        (
            "a pass at HEAD on a clean tree",
            out(HEAD, GateTree::Clean),
            Some(passed.clone()),
            Verdict::Yes,
        ),
        (
            "a pass at another commit",
            out(OTHER, GateTree::Clean),
            Some(passed.clone()),
            no(OTHER),
        ),
        (
            "a failure at HEAD",
            out(HEAD, GateTree::Clean),
            Some(record(HEAD, GateTree::Clean, failed())),
            no(HEAD),
        ),
        (
            "a timeout at HEAD",
            out(HEAD, GateTree::Clean),
            Some(record(HEAD, GateTree::Clean, GateOutcome::TimedOut)),
            no(HEAD),
        ),
        ("no gate", out(HEAD, GateTree::Clean), None, no(HEAD)),
        (
            "a dirty tree now",
            out(HEAD, GateTree::NotClean),
            Some(passed.clone()),
            no(HEAD),
        ),
        (
            "a pass of a tree that was not clean",
            out(HEAD, GateTree::Clean),
            Some(record(HEAD, GateTree::NotClean, GateOutcome::Passed)),
            no(HEAD),
        ),
        ("no worktree", Worktree::None, None, Verdict::Yes),
        (
            "no worktree, a failed gate",
            Worktree::None,
            Some(record(HEAD, GateTree::Clean, failed())),
            Verdict::Yes,
        ),
    ];
    for (name, worktree, gate, expected) in rows {
        assert_eq!(board_done_verdict(&worktree, gate.as_ref()), expected, "{name}");
    }
}

#[test]
fn the_message_of_a_no_names_the_short_commit_and_what_to_do() {
    let verdict = Verdict::No { head: head(HEAD) };

    assert_eq!(
        verdict.message(),
        "no gate passed at 26b65de: run agent gate in your worktree, then board_done again"
    );
}

#[test]
fn the_message_of_a_yes_is_empty() {
    assert_eq!(Verdict::Yes.message(), "");
}
