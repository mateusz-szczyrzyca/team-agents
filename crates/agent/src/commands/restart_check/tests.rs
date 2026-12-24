//! The lines `agent restart-check` prints: one for each blocker, and the words of what the harness owes.

use agent_core::decide::restart::RestartBlocker;
use agent_core::decide::wait::Obligation;
use agent_core::ids::{AgentName, RoundId, TaskId, TeamId};

use super::{line, owed};

/// The task `name`, a valid task ID.
fn task(name: &str) -> TaskId {
    name.parse().expect("a valid task ID")
}

/// The round `name`, a valid round ID.
fn round(name: &str) -> RoundId {
    name.parse().expect("a valid round ID")
}

#[test]
fn each_blocker_is_told_by_its_task_worker_team_or_round() {
    let round = round("round-20261111-153001-q1w2");
    let cases = [
        (
            RestartBlocker::Run {
                task: task("task-20261111-153001-k3x9"),
            },
            "task-20261111-153001-k3x9  a run is in progress".to_owned(),
        ),
        (
            RestartBlocker::PoolWorker {
                worker: "glm-1".parse::<AgentName>().unwrap(),
                team: "team-20261111-153001-a1b2".parse::<TeamId>().unwrap(),
            },
            "glm-1  a pool worker serves team-20261111-153001-a1b2".to_owned(),
        ),
        (
            RestartBlocker::Harness {
                round: round.clone(),
                obligation: Obligation::Gate,
            },
            "round-20261111-153001-q1w2  the harness owes a gate".to_owned(),
        ),
        (
            RestartBlocker::Harness {
                round: round.clone(),
                obligation: Obligation::LeadPullRequest { pr: 12 },
            },
            "round-20261111-153001-q1w2  the harness owes the merge of pull request #12".to_owned(),
        ),
        (
            RestartBlocker::StageJob { round: round.clone() },
            "round-20261111-153001-q1w2  a stage check is queued or running".to_owned(),
        ),
    ];

    for (blocker, expected) in cases {
        assert_eq!(line(&blocker), expected);
    }
}

#[test]
fn what_the_harness_owes_is_named_as_the_harness_does_its_work() {
    let cases = [
        (Obligation::Merge, "a merge"),
        (Obligation::Gate, "a gate"),
        (Obligation::Worker, "the answer of a pool worker"),
        (Obligation::FreeInvestigator, "a free investigator"),
        (Obligation::FreeSecurityChecker, "a free security checker"),
        (Obligation::Security, "a security check"),
        (Obligation::QueuedRun, "a run to start"),
    ];

    for (obligation, expected) in cases {
        assert_eq!(owed(obligation), expected);
    }
}
