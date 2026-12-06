//! Who held a task before the agent that holds it now: the records of the hand-overs the ladder made, oldest first.

use serde::{Deserialize, Serialize};

use super::Participant;
use super::values::Timestamp;
use crate::ids::{AgentName, TaskId};
use crate::kinds::{Role, Tier};

/// How a new holder of a task was chosen: by the harness (which enforces tier progression) or without tier progression (a human choice or a lead rotation).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    /// The harness chose the agent: a task is never given to a lower tier.
    Harness,
    /// The harness chose the agent through `[replacement]` (`replacement::choose`): tier progression holds, except that
    /// the task of a solo agent or a coordinator of an investigator may go to a normal agent.
    Replacement,
    /// A human chose the agent (`agent swap`), or a lead rotation selected it: any tier is allowed.
    Human,
}

/// A hand-over of one task from one agent to another.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Holding {
    /// The agent the task was taken from: it held the task until [`Holding::until`].
    pub agent: Participant,
    /// When the task was given to the agent that holds it now.
    pub until: Timestamp,
    /// Whether a human chose the agent that holds the task now (`agent swap`, a task trade). Such a hand-over is not
    /// counted against the harness's replacement allowance. Omitted when false, so holdings written before the field
    /// existed read as harness choices.
    #[serde(default, skip_serializing_if = "is_false")]
    pub by_human: bool,
}

/// Whether `value` is false: the serde skip predicate of [`Holding::by_human`], which keeps a false flag out of the
/// persisted shape.
fn is_false(value: &bool) -> bool {
    !*value
}

/// Why [`State::hand_over_task`](super::State::hand_over_task) refused to give a task to another agent.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HandOverError {
    /// The task is not in the state.
    #[error("task {task} is not in the state")]
    NoTask {
        /// The task.
        task: TaskId,
    },
    /// The task's role is never handed over: a worker serves one request, a reviewer one review.
    #[error("task {task} is a {role} and is never handed over")]
    Role {
        /// The task.
        task: TaskId,
        /// Its role.
        role: Role,
    },
    /// The agent named is the one that holds the task.
    #[error("task {task} is already held by that agent")]
    SameHolder {
        /// The task.
        task: TaskId,
    },
    /// The agent named is already in the task's team: one agent has one place in a team.
    #[error("{agent} is already in the team of task {task}")]
    InTeam {
        /// The task.
        task: TaskId,
        /// The agent's name.
        agent: String,
    },
    /// The agent named is of a lower tier than the one that holds the task: a task is never given to a lower tier.
    #[error("task {task} is held by a {held} agent and is not given to a {holder} one")]
    LowerTier {
        /// The task.
        task: TaskId,
        /// The tier of the agent named.
        holder: Tier,
        /// The tier of the agent that holds the task.
        held: Tier,
    },
    /// A worker serves requests rather than holding a solo, coordinator or member task.
    #[error("worker {agent} cannot hold task {task}")]
    Worker {
        /// The task whose holder would be invalid.
        task: TaskId,
        /// The worker selected as the new holder.
        agent: AgentName,
    },
    /// A run of the task is going: its agent still works on it.
    #[error("a run of task {task} is going")]
    InRun {
        /// The task.
        task: TaskId,
    },
}

#[cfg(test)]
mod tests;
