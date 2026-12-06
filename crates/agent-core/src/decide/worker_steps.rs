//! Pure decisions for giving a holder's marked plan steps to workers.

use std::collections::BTreeMap;
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::ids::ItemId;
use crate::plan::{Check, Plan, Step};
use crate::repo_path::RepoPath;
use crate::state::Timestamp;

/// A plan step ID; shares the plan's existing identifier and validation.
pub type StepId = ItemId;

/// The numeric ID of a bus worker request, independent of the runtime adapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RequestId(pub NonZeroU64);

/// A task's worker-step record; a missing file is represented by the empty default.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerSteps {
    /// State of each step the harness has considered giving to a worker.
    pub steps: BTreeMap<StepId, WorkerStep>,
}

/// Where a harness-managed worker step is in its life.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum WorkerStep {
    /// No worker has accepted the step yet.
    Waiting {
        /// When the step first began waiting.
        since: Timestamp,
        /// The last refusal, retained for the holder and diagnostics.
        last_refusal: String,
    },
    /// The bus accepted a request for the step.
    Out {
        /// Request that owns the step while unfinished.
        request: RequestId,
        /// When the harness submitted the request.
        given: Timestamp,
    },
    /// The holder must finish the step; it must never be given out again.
    HandedBack {
        /// When the harness returned the step.
        at: Timestamp,
        /// Why the worker path ended.
        why: HandBack,
    },
}

/// Why the harness returns a step to its holder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HandBack {
    /// No worker accepted the step within its configured wait.
    NoWorker,
    /// The request exhausted its worker tries.
    TriesFailed,
}

/// Bus request status as facts for a core decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestStatus {
    /// Waiting for an available worker.
    Queued,
    /// Accepted; its worker task is being created.
    Starting,
    /// The worker is doing the request.
    Running,
    /// The result went to the requester.
    Done,
    /// The request ended unsuccessfully.
    Failed,
    /// The worker returned its questions to the holder, ending this request.
    Unclear,
}

/// Only the bus facts needed to decide which step may go out next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TaskRequest {
    /// Bus request number, increasing in creation order.
    pub id: RequestId,
    /// Plan step, absent on requests in the old form.
    pub step: Option<StepId>,
    /// Current bus state.
    pub status: RequestStatus,
}

/// The content of a request built from a plan step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepRequestText {
    /// The goal, naming the item and step.
    pub goal: String,
    /// Worktree where the requester's plan lives.
    pub workdir: PathBuf,
    /// Step note with its harness control lines removed.
    pub steps: String,
    /// How the worker must return its result.
    pub returns: String,
    /// Paths from the step's `Files:` line.
    pub files: Vec<RepoPath>,
    /// Check from the step, absent if none was specified.
    pub check: Option<Check>,
    /// Step title in the holder's words.
    pub doing: String,
}

/// First eligible step in plan order, within the per-task unfinished-out limit.
#[must_use]
pub fn next_step(_plan: &Plan, _record: &WorkerSteps, _requests: &[TaskRequest], _limit: u32) -> Option<StepId> {
    None
}

/// Builds the request for a step borrowed from `plan`; eligibility is decided by [`next_step`].
#[must_use]
pub fn request_for(_plan: &Plan, _step: &Step, _item_title: &str, worktree: &Path) -> StepRequestText {
    StepRequestText {
        goal: String::new(),
        workdir: worktree.to_path_buf(),
        steps: String::new(),
        returns: String::new(),
        files: Vec::new(),
        check: None,
        doing: String::new(),
    }
}

/// Why a tracked step goes back now; `wait_minutes = 0` disables the waiting deadline.
#[must_use]
pub fn hand_back(
    _record: &WorkerSteps,
    _step: StepId,
    _now: Timestamp,
    _wait_minutes: u64,
    _requests: &[TaskRequest],
) -> Option<HandBack> {
    None
}

#[cfg(test)]
mod tests;
