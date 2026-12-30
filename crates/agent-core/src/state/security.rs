//! Security check state: whether a pull request passed review and what came next.
//!
//! Stored in the optional `security` field of an item.

use serde::{Deserialize, Serialize};

use crate::ids::{AgentName, TaskId};
use crate::state::values::CommitId;

/// The state of a security check for one pull request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecurityCheckState {
    /// The commit ID the check was asked for.
    pub tip: CommitId,
    /// The checker's task, absent before a checker is assigned.
    pub task: Option<TaskId>,
    /// The assigned investigator, absent before a checker is assigned.
    pub agent: Option<AgentName>,
    /// What the check found or is doing.
    pub state: SecurityState,
    /// The number of item fix passes when this state was saved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fix_passes: Option<u32>,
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
