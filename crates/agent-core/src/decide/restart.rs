//! The bounded restart allowance of one task-list lineage, independent of team identities, and the decision of
//! `agent restart-check`: what a restart of the daemon would cut now.

use super::wait::{Obligation, WaitOwner, Waiting};
use crate::ids::{AgentName, RoundId, TaskId, TeamId};
use serde::{Deserialize, Serialize};
use std::num::NonZeroU32;

/// Replacements already reserved for a task-list lineage; zero for a newly submitted task list.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RestartCount(
    /// Number of already reserved replacements.
    pub u32,
);

/// Whether one more replacement may be reserved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Reserve this ordinal before removing the old team.
    Restart(NonZeroU32),
    /// No replacement remains in the configured allowance.
    Exhausted,
}

/// Decides whether another restart fits the allowance, without overflowing at its maximum.
#[must_use]
pub fn decide(used: RestartCount, limit: u32) -> Decision {
    match used.0.checked_add(1).and_then(NonZeroU32::new) {
        Some(next) if next.get() <= limit => Decision::Restart(next),
        Some(_) | None => Decision::Exhausted,
    }
}

/// One thing a restart of the daemon would cut now, as told by `agent restart-check`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum RestartBlocker {
    /// A run of a task is in progress: a member, lead, reviewer, investigator or security checker.
    Run {
        /// The task whose run would be cut.
        task: TaskId,
    },
    /// A pool worker serves a `delegate` request of a team.
    PoolWorker {
        /// The worker that would be cut.
        worker: AgentName,
        /// The team whose request it serves.
        team: TeamId,
    },
    /// A round waits for an action the harness owes: a gate, a merge, a stage check.
    Harness {
        /// The round that waits.
        round: RoundId,
        /// The harness's action the round waits for.
        obligation: Obligation,
    },
    /// A stage check job of a round is queued or running in the gate service. A stage check of a stage before its task
    /// starts belongs to no round and is not listed: the daemon cannot name it by round.
    StageJob {
        /// The round whose stage check would be cut.
        round: RoundId,
    },
}

/// A pool worker that serves a team now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServingWorker {
    /// The worker's name.
    pub worker: AgentName,
    /// The team whose delegation it serves.
    pub team: TeamId,
}

/// A round that is open and idle, with what it waits for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoundWait {
    /// The round.
    pub round: RoundId,
    /// What the round waits for, as the owner's wait decision tells it.
    pub waiting: Waiting,
}

/// What the daemon has in progress at one moment: the input of [`blockers`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RestartFacts {
    /// The tasks whose run is in progress.
    pub runs: Vec<TaskId>,
    /// The pool workers serving a team now.
    pub serving: Vec<ServingWorker>,
    /// The open rounds that are idle, with what each waits for.
    pub round_waits: Vec<RoundWait>,
    /// The rounds that have a stage check job queued or running in the gate service, each once.
    pub stage_jobs: Vec<RoundId>,
}

/// Lists what a restart of the daemon would cut, given what it has in progress: runs, pool workers, the harness's owed
/// obligations and stage jobs. An empty list means a restart cuts nothing.
#[must_use]
pub fn blockers(facts: &RestartFacts) -> Vec<RestartBlocker> {
    let runs = facts.runs.iter().map(|task| RestartBlocker::Run { task: task.clone() });
    let serving = facts.serving.iter().map(|worker| RestartBlocker::PoolWorker {
        worker: worker.worker.clone(),
        team: worker.team.clone(),
    });
    let owed = facts.round_waits.iter().filter_map(|wait| match wait.waiting {
        Waiting::For(obligation) if obligation.owner() == WaitOwner::Harness => Some(RestartBlocker::Harness {
            round: wait.round.clone(),
            obligation,
        }),
        Waiting::For(_) | Waiting::Provider | Waiting::Resume | Waiting::Unpause | Waiting::Defect => None,
    });
    let stages = facts
        .stage_jobs
        .iter()
        .map(|round| RestartBlocker::StageJob { round: round.clone() });
    runs.chain(serving).chain(owed).chain(stages).collect()
}

#[cfg(test)]
mod tests;
