use super::*;
use crate::decide::wait::{Obligation, Waiting};
use crate::ids::{AgentName, RoundId, TaskId, TeamId};

#[test]
fn restart_budget_reserves_one_ordinal_only_below_the_limit() {
    for (used, limit, expected) in [
        (0, 0, Decision::Exhausted),
        (0, 1, Decision::Restart(NonZeroU32::new(1).unwrap())),
        (1, 1, Decision::Exhausted),
        (2, 1, Decision::Exhausted),
        (1, 2, Decision::Restart(NonZeroU32::new(2).unwrap())),
        (
            u32::MAX - 1,
            u32::MAX,
            Decision::Restart(NonZeroU32::new(u32::MAX).unwrap()),
        ),
        (u32::MAX, u32::MAX, Decision::Exhausted),
        (u32::MAX, 0, Decision::Exhausted),
    ] {
        assert_eq!(
            decide(RestartCount(used), limit),
            expected,
            "used={used}, limit={limit}"
        );
    }
}

/// The task `name`, a valid task ID.
fn task(name: &str) -> TaskId {
    name.parse().expect("a valid task ID")
}

/// The round `name`, a valid round ID.
fn round(name: &str) -> RoundId {
    name.parse().expect("a valid round ID")
}

/// The team `name`, a valid team ID.
fn team(name: &str) -> TeamId {
    name.parse().expect("a valid team ID")
}

/// The agent `name`, a valid agent name.
fn agent(name: &str) -> AgentName {
    name.parse().expect("a valid agent name")
}

#[test]
fn an_idle_daemon_has_no_blockers() {
    assert_eq!(blockers(&RestartFacts::default()), Vec::new());
}

#[test]
fn a_running_member_blocks() {
    let facts = RestartFacts {
        runs: vec![task("task-20261111-153001-k3x9")],
        ..RestartFacts::default()
    };

    assert_eq!(
        blockers(&facts),
        vec![RestartBlocker::Run {
            task: task("task-20261111-153001-k3x9"),
        }]
    );
}

#[test]
fn a_pool_worker_serving_a_team_blocks() {
    let facts = RestartFacts {
        serving: vec![ServingWorker {
            worker: agent("worker-a"),
            team: team("team-20261111-153001-a1b2"),
        }],
        ..RestartFacts::default()
    };

    assert_eq!(
        blockers(&facts),
        vec![RestartBlocker::PoolWorker {
            worker: agent("worker-a"),
            team: team("team-20261111-153001-a1b2"),
        }]
    );
}

#[test]
fn a_gate_the_harness_owes_blocks() {
    let facts = RestartFacts {
        round_waits: vec![RoundWait {
            round: round("round-20261111-153001-q1w2"),
            waiting: Waiting::For(Obligation::Gate),
        }],
        ..RestartFacts::default()
    };

    assert_eq!(
        blockers(&facts),
        vec![RestartBlocker::Harness {
            round: round("round-20261111-153001-q1w2"),
            obligation: Obligation::Gate,
        }]
    );
}

#[test]
fn a_merge_the_harness_owes_blocks() {
    let facts = RestartFacts {
        round_waits: vec![RoundWait {
            round: round("round-20261111-153001-q1w2"),
            waiting: Waiting::For(Obligation::Merge),
        }],
        ..RestartFacts::default()
    };

    assert_eq!(
        blockers(&facts),
        vec![RestartBlocker::Harness {
            round: round("round-20261111-153001-q1w2"),
            obligation: Obligation::Merge,
        }]
    );
}

#[test]
fn a_round_waiting_for_the_human_does_not_block() {
    let facts = RestartFacts {
        round_waits: vec![RoundWait {
            round: round("round-20261111-153001-q1w2"),
            waiting: Waiting::For(Obligation::Human),
        }],
        ..RestartFacts::default()
    };

    assert_eq!(blockers(&facts), Vec::new());
}

#[test]
fn a_stage_job_of_a_round_blocks() {
    let facts = RestartFacts {
        stage_jobs: vec![round("round-20261111-153001-q1w2")],
        ..RestartFacts::default()
    };

    assert_eq!(
        blockers(&facts),
        vec![RestartBlocker::StageJob {
            round: round("round-20261111-153001-q1w2"),
        }]
    );
}
