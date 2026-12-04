//! Integration-team publication, fix update, and merge run on the coordinator's branch and record its gate.

use agent_core::history::{EventKind, EventRecord, HistoryEvent, Record};
use agent_core::ids::TeamId;
use agent_core::state::{Completion, GateOutcome, ItemPhase, MergeMode};
use agent_runtime::history::Reader;

use super::history_stories_tests::gate_when_committed;
use super::rig::{ONE, Rig, investigator, normal};

/// A reviewer that approves.
const APPROVING: &str = "verify:VERDICT: APPROVE\\nSUMMARY: fine";

/// A reviewer that asks for changes once and approves on the second pass.
const CHANGES_ONCE: &str = "verify:VERDICT: REQUEST_CHANGES\\nFINDINGS\\n1. [MAJOR] TDD-2 src/lib.rs:7 — the case is untested → add coverage\\n   CHECK: read src/lib.rs:7,verify:VERDICT: APPROVE\\nSUMMARY: fixed";

/// The history events recorded for `team`, in sequence order.
fn events(rig: &Rig, team: &TeamId) -> Vec<EventRecord> {
    Reader::open(&rig.home.history_file())
        .unwrap()
        .team_records(team)
        .unwrap()
        .into_iter()
        .filter_map(|stored| match stored.record {
            Record::Event(event) => Some(*event),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn integration_team_publishes_updates_after_fix_and_merges_with_coordinator_gate() {
    let mut rig = Rig::new(
        &[
            investigator("inv-lead", "sleep,lead-gated,fix-work"),
            normal("claude-1", "commit-clean"),
            investigator("inv-r1", CHANGES_ONCE),
            investigator("inv-r2", APPROVING),
        ],
        5,
        true,
    )
    .await;
    rig.start().await;

    let (team, tasks) = rig
        .run(&["inv-lead", "claude-1"], ONE, MergeMode::Autopilot, Some("inv-lead"))
        .await;
    gate_when_committed(&rig, &tasks[0], 2).await;
    let state = rig
        .item_where("1.1", "merged after fix pass", |phase| {
            matches!(phase, ItemPhase::Done { .. })
        })
        .await;
    rig.stop().await.unwrap();

    let coordinator_branch = format!("agents/inv-lead/{}", tasks[0]);
    assert!(matches!(
        state.team(&team).unwrap().item("1.1".parse().unwrap()).unwrap().phase(),
        ItemPhase::Done {
            completion: Completion::Merged { pr, .. }
        } if pr.branch.as_str() == coordinator_branch
    ));

    let pulls = rig.github.pulls();
    assert_eq!(pulls.len(), 1);
    assert_eq!(pulls[0].head, coordinator_branch);

    let events = events(&rig, &team);
    let kinds: Vec<EventKind> = events.iter().map(|record| record.event.kind()).collect();
    assert_eq!(
        kinds.iter().filter(|kind| **kind == EventKind::PullOpened).count(),
        1,
        "{kinds:?}"
    );
    assert_eq!(
        kinds.iter().filter(|kind| **kind == EventKind::FixPassStarted).count(),
        1,
        "{kinds:?}"
    );
    assert_eq!(
        kinds.iter().filter(|kind| **kind == EventKind::PullPushed).count(),
        1,
        "{kinds:?}"
    );
    assert_eq!(
        kinds.iter().filter(|kind| **kind == EventKind::PullMerged).count(),
        1,
        "{kinds:?}"
    );

    let gate_events: Vec<_> = events
        .iter()
        .filter_map(|record| match &record.event {
            HistoryEvent::Gate { task, record, .. } => Some((task, record)),
            _ => None,
        })
        .collect();
    assert_eq!(
        gate_events.len(),
        1,
        "expected coordinator gate event in history: {kinds:?}"
    );
    for (task, record) in gate_events {
        assert_eq!(task, &tasks[0]);
        assert_eq!(record.result.outcome, GateOutcome::Passed);
    }
}
