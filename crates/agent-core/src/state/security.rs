//! Security check state: whether a pull request passed review and what came next.
//!
//! Stored in the state as the `security` field of a team.

use serde::{Deserialize, Serialize};

use crate::ids::{AgentName, TaskId};
use crate::state::values::CommitId;

/// The state of a security check for one pull request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecurityCheckState {
    /// The commit ID the check was asked for.
    pub tip: CommitId,
    /// The task the pull request belongs to; `None` means the task was deleted.
    pub task: Option<TaskId>,
    /// The investigator assigned to the check; `None` means any free investigator.
    pub agent: Option<AgentName>,
    /// What the check found or is doing.
    #[serde(flatten)]
    pub state: SecurityState,
}

/// What a security check found or is doing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum SecurityState {
    /// The check is running.
    Running,
    /// The check passed.
    Passed,
    /// The check was skipped.
    Skipped,
    /// The check was blocked.
    Blocked,
    /// The check is asking a human.
    AskingHuman {
        /// The question number the investigator assigned.
        question: std::num::NonZeroU32,
    },
    /// A human allowed the pull request.
    Allowed,
    /// A human refused the pull request.
    Refused,
}
