//! A team of a repository in the per-item mode publishes each item as a pull request of its own, from the branch of the
//! member that holds it, and the coordinator never runs a gate.

use agent_core::history::{HistoryEvent, Record};
use agent_core::state::{GateOutcome, ItemPhase, MergeMode};
use agent_runtime::history::Reader;

use super::history_stories_tests::gate_when_committed;
use super::rig::{PARALLEL, Rig, investigator, normal};

#[tokio::test]
async fn a_per_item_team_opens_one_pull_request_for_each_item_from_the_branch_of_its_member() {
    let mut rig = Rig::new(
        &[
            investigator("inv-lead", "sleep"),
            normal("claude-1", "gated"),
            normal("claude-2", "gated"),
            // The reviewers only have to exist: the test ends when both pull requests are in review.
            investigator("inv-r1", "sleep"),
            investigator("inv-r2", "sleep"),
        ],
        5,
        true,
    )
    .await;
    // `[repos.example]` is the last table of the configuration: the key goes into it.
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    std::fs::write(rig.home.config_file(), format!("{config}publication = \"per-item\"\n")).unwrap();
    rig.start().await;

    let (team, tasks) = rig
        .run(
            &["inv-lead", "claude-1", "claude-2"],
            PARALLEL,
            MergeMode::Autopilot,
            Some("inv-lead"),
        )
        .await;
    gate_when_committed(&rig, &tasks[1], 1).await;
    gate_when_committed(&rig, &tasks[2], 1).await;
    rig.wait_for("both items to be in review", || {
        let state = rig.state();
        let Some(found) = state.team(&team) else {
            return false;
        };
        ["1.1", "2.1"].iter().all(|id| {
            found
                .item(id.parse().unwrap())
                .is_some_and(|progress| matches!(progress.phase(), ItemPhase::InReview { .. }))
        })
    })
    .await;
    rig.stop().await.unwrap();

    let mut heads: Vec<String> = rig.github.pulls().iter().map(|pull| pull.head.clone()).collect();
    heads.sort();
    let mut branches = vec![
        format!("agents/claude-1/{}-1.1", tasks[1]),
        format!("agents/claude-2/{}-2.1", tasks[2]),
    ];
    branches.sort();
    assert_eq!(heads, branches);

    let records = Reader::open(&rig.home.history_file())
        .unwrap()
        .team_records(&team)
        .unwrap();
    let gated: Vec<_> = records
        .into_iter()
        .filter_map(|stored| match stored.record {
            Record::Event(event) => match event.event {
                HistoryEvent::Gate { task, record, .. } => Some((task, record.result.outcome)),
                _ => None,
            },
            _ => None,
        })
        .collect();
    assert!(
        gated.iter().all(|(_, outcome)| *outcome == GateOutcome::Passed),
        "{gated:?}"
    );
    assert!(gated.iter().all(|(task, _)| *task != tasks[0]), "{gated:?}");
    assert!(gated.iter().any(|(task, _)| *task == tasks[1]), "{gated:?}");
    assert!(gated.iter().any(|(task, _)| *task == tasks[2]), "{gated:?}");
}
