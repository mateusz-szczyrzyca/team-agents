//! Pure decisions for giving a holder's marked plan steps to workers.

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::ids::ItemId;
use crate::plan::{Check, Doer, Plan, Step, StepState};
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

/// Refusals that cannot be retried until the holder edits its plan.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RefusedSteps {
    /// Exact plan text at the last permanent refusal.
    pub plan: String,
    /// Steps refused under that plan version.
    pub steps: BTreeSet<StepId>,
}

/// Selects a step while preserving missing requests and permanent refusals.
#[must_use]
pub fn next_assignment(
    _plan: &Plan,
    _source: &str,
    _record: &WorkerSteps,
    _requests: &[TaskRequest],
    _refused: &RefusedSteps,
    _limit: u32,
) -> Option<StepId> {
    None
}

/// Recovers bus-accepted steps after an interrupted record write; returns whether the record changed.
pub fn recover_assignments(_record: &mut WorkerSteps, _requests: &[TaskRequest], _now: Timestamp) -> bool {
    false
}

/// Records a transient refusal, preserving the first waiting time; returns whether the cause changed.
pub fn record_waiting(_record: &mut WorkerSteps, _step: StepId, _cause: &str, _now: Timestamp) -> bool {
    false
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
pub fn next_step(plan: &Plan, record: &WorkerSteps, requests: &[TaskRequest], limit: u32) -> Option<StepId> {
    let out = record
        .steps
        .values()
        .filter(|state| match state {
            WorkerStep::Out { request, .. } => requests.iter().any(|r| r.id == *request && r.status.unfinished()),
            WorkerStep::Waiting { .. } | WorkerStep::HandedBack { .. } => false,
        })
        .fold(0_u32, |count, _| count.saturating_add(1));
    if limit == 0 || out >= limit {
        return None;
    }
    plan.steps()
        .find(|step| {
            step.state() == StepState::Todo
                && step.doer() == Doer::Worker
                && !step.files().is_empty()
                && step.check().is_some_and(Check::shows_a_result)
                && step
                    .after()
                    .iter()
                    .all(|id| plan.step(id).is_some_and(|s| s.state() == StepState::Done))
                && !matches!(record.steps.get(&step.id()), Some(WorkerStep::HandedBack { .. }))
                && !requests.iter().any(|r| {
                    r.step == Some(step.id())
                        && match r.status {
                            RequestStatus::Queued
                            | RequestStatus::Starting
                            | RequestStatus::Running
                            | RequestStatus::Done
                            | RequestStatus::Unclear => true,
                            RequestStatus::Failed => false,
                        }
                })
        })
        .map(Step::id)
}

impl RequestStatus {
    /// Whether a request still owns its step and counts toward the task's limit.
    const fn unfinished(self) -> bool {
        match self {
            Self::Queued | Self::Starting | Self::Running => true,
            Self::Done | Self::Failed | Self::Unclear => false,
        }
    }
}

/// Builds the request for a step borrowed from `plan`; eligibility is decided by [`next_step`].
#[must_use]
pub fn request_for(_plan: &Plan, step: &Step, item_title: &str, worktree: &Path) -> StepRequestText {
    StepRequestText {
        goal: format!("Step {} of item {item_title}: {}", step.id(), step.title()),
        workdir: worktree.to_path_buf(),
        steps: step
            .note()
            .lines()
            .filter(|line| !["By:", "For:", "After:"].iter().any(|prefix| line.starts_with(prefix)))
            .collect::<Vec<_>>()
            .join("\n"),
        returns: "Commit the files of the Files: line; say in one line what you changed".to_owned(),
        files: step.files().to_vec(),
        check: step.check().cloned(),
        doing: step.title().to_owned(),
    }
}

/// Why a tracked step goes back now; `wait_minutes = 0` disables the waiting deadline.
#[must_use]
pub fn hand_back(
    record: &WorkerSteps,
    step: StepId,
    now: Timestamp,
    wait_minutes: u64,
    requests: &[TaskRequest],
) -> Option<HandBack> {
    let state = record.steps.get(&step)?;
    if matches!(state, WorkerStep::HandedBack { .. }) {
        return None;
    }
    if requests
        .iter()
        .filter(|r| r.step == Some(step))
        .max_by_key(|r| r.id)
        .is_some_and(|r| r.status == RequestStatus::Failed)
    {
        return Some(HandBack::TriesFailed);
    }
    match state {
        WorkerStep::Waiting { since, .. } if wait_minutes > 0 => {
            let elapsed = (now.as_utc() - since.as_utc()).whole_minutes().max(0).unsigned_abs();
            (elapsed >= wait_minutes).then_some(HandBack::NoWorker)
        }
        WorkerStep::Waiting { .. } | WorkerStep::Out { .. } | WorkerStep::HandedBack { .. } => None,
    }
}

#[cfg(test)]
mod tests;
