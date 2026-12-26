//! Pure decisions for giving a holder's marked plan steps to workers.

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::ids::ItemId;
use crate::plan::{Check, Doer, Plan, Step, StepState};
use crate::repo_path::{PathPatterns, RepoPath};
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

/// Holder notices already delivered for accepted requests.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerStepNotices {
    /// Latest request announced for each plan step.
    pub requests: BTreeMap<StepId, RequestId>,
}

/// Accepted assignments whose holder notice still needs delivery.
#[must_use]
pub fn pending_notices(record: &WorkerSteps, notices: &WorkerStepNotices) -> Vec<(StepId, RequestId)> {
    let mut pending = Vec::new();
    for (step, state) in &record.steps {
        match state {
            WorkerStep::Out { request, .. } if notices.requests.get(step) != Some(request) => {
                pending.push((*step, *request));
            }
            WorkerStep::Out { .. } | WorkerStep::Waiting { .. } | WorkerStep::HandedBack { .. } => {}
        }
    }
    pending
}

/// Durable holder notices for steps returned by the harness; absent on older tasks.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerStepReturns {
    /// Reasons retained before the corresponding hand-back record is saved.
    pub notices: BTreeMap<StepId, ReturnNotice>,
}

/// The reason and delivery state of one permanent hand-back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReturnNotice {
    /// Original decision time, preserved during recovery.
    pub at: Timestamp,
    /// Why the worker path ended.
    pub why: HandBack,
    /// Explanation inserted into the holder's catalog prompt.
    pub reason: String,
    /// Whether the holder has received the notice.
    pub delivery: ReturnDelivery,
}

/// Delivery state retained across daemon restarts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReturnDelivery {
    /// The notice still needs to reach the holder.
    Pending,
    /// The bus accepted the notice.
    Sent,
}

/// Prepares new hand-backs for current todo steps and recovers pending ones.
///
/// Returns whether either record changed; if so, save notices before the step record.
#[must_use]
pub fn prepare_returns(
    plan: &Plan,
    record: &mut WorkerSteps,
    returns: &mut WorkerStepReturns,
    now: Timestamp,
    wait_minutes: u64,
    requests: &[TaskRequest],
) -> bool {
    let mut changed = false;
    for step in record.steps.keys() {
        if plan.step(step).is_some_and(|step| step.state() == StepState::Todo)
            && let std::collections::btree_map::Entry::Vacant(entry) = returns.notices.entry(*step)
            && let Some(notice) = return_notice(record, *step, now, wait_minutes, requests)
        {
            entry.insert(notice);
            changed = true;
        }
    }
    for (step, notice) in &returns.notices {
        if notice.delivery == ReturnDelivery::Pending {
            let returned = WorkerStep::HandedBack {
                at: notice.at,
                why: notice.why,
            };
            if record.steps.get(step) != Some(&returned) {
                record.steps.insert(*step, returned);
                changed = true;
            }
        }
    }
    changed
}

/// Explains a hand-back while the waiting or request facts are still available.
fn return_notice(
    record: &WorkerSteps,
    step: StepId,
    now: Timestamp,
    wait_minutes: u64,
    requests: &[TaskRequest],
) -> Option<ReturnNotice> {
    let why = hand_back(record, step, now, wait_minutes, requests)?;
    let reason = match why {
        HandBack::NoWorker => {
            let WorkerStep::Waiting { last_refusal, .. } = record.steps.get(&step)? else {
                return None;
            };
            format!("no worker was free for {wait_minutes} minutes (last answer: {last_refusal})")
        }
        HandBack::TriesFailed => {
            let request = requests
                .iter()
                .filter(|request| request.step == Some(step))
                .max_by_key(|request| request.id)?;
            format!(
                "two workers' results were wrong — read the result messages of request H{}",
                request.id.0
            )
        }
    };
    Some(ReturnNotice {
        at: now,
        why,
        reason,
        delivery: ReturnDelivery::Pending,
    })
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

/// The highest worker request of a task when its holder moved to another item; a missing file is the empty default.
///
/// Requests at or below it were made for an earlier item's plan, whose step numbers the new plan reuses: counted, a
/// finished one would keep the new plan's step of the same number from every worker (#1007).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestFloor {
    /// The highest request of an earlier item; `None` when the task had none.
    pub request: Option<RequestId>,
}

impl RequestFloor {
    /// Whether `request` was made after the floor, so it belongs to the current item.
    #[must_use]
    pub fn admits(self, request: RequestId) -> bool {
        self.request.is_none_or(|floor| request > floor)
    }

    /// The floor raised to the highest of `requests`; it never goes down.
    #[must_use]
    pub fn raised(self, requests: impl IntoIterator<Item = RequestId>) -> Self {
        Self {
            request: requests.into_iter().chain(self.request).max(),
        }
    }
}

/// Selects a step while preserving missing requests and permanent refusals.
#[must_use]
pub fn next_assignment(
    plan: &Plan,
    source: &str,
    record: &WorkerSteps,
    requests: &[TaskRequest],
    refused: &RefusedSteps,
    limit: u32,
) -> Option<StepId> {
    next_assignment_with_paths(plan, source, record, requests, refused, limit, &PathPatterns::default())
}

/// Selects an eligible step for automatic assignment using the repository's worker path patterns.
#[must_use]
pub fn next_assignment_with_paths(
    plan: &Plan,
    source: &str,
    record: &WorkerSteps,
    requests: &[TaskRequest],
    refused: &RefusedSteps,
    limit: u32,
    worker_paths: &PathPatterns,
) -> Option<StepId> {
    let mut excluded = if refused.plan == source {
        refused.steps.clone()
    } else {
        BTreeSet::new()
    };
    for (step, state) in &record.steps {
        if let WorkerStep::Out { request, .. } = state
            && !requests.iter().any(|r| r.id == *request)
        {
            excluded.insert(*step);
        }
    }
    choose_step(plan, record, requests, limit, &excluded, worker_paths)
}

/// Recovers bus-accepted steps after an interrupted record write; returns whether the record changed.
pub fn recover_assignments(record: &mut WorkerSteps, requests: &[TaskRequest], now: Timestamp) -> bool {
    let mut changed = false;
    for request in requests {
        let Some(step) = request.step else { continue };
        match record.steps.get(&step) {
            Some(WorkerStep::HandedBack { .. }) => continue,
            Some(WorkerStep::Waiting { .. }) if !request.status.unfinished() => continue,
            Some(WorkerStep::Out { request: saved, .. }) if *saved >= request.id => continue,
            Some(WorkerStep::Out { .. } | WorkerStep::Waiting { .. }) | None => {}
        }
        record.steps.insert(
            step,
            WorkerStep::Out {
                request: request.id,
                given: now,
            },
        );
        changed = true;
    }
    changed
}

/// Recovers only requests claimed by the harness or already tracked as out in its record.
pub fn recover_claimed_assignments(
    record: &mut WorkerSteps,
    claims: &BTreeSet<StepId>,
    requests: &[TaskRequest],
    now: Timestamp,
) -> bool {
    let claimed: Vec<_> = requests
        .iter()
        .filter(|request| {
            request.step.is_some_and(|step| {
                claims.contains(&step) || matches!(record.steps.get(&step), Some(WorkerStep::Out { .. }))
            })
        })
        .copied()
        .collect();
    recover_assignments(record, &claimed, now)
}

/// Records a transient refusal, preserving the first waiting time; returns whether the cause changed.
pub fn record_waiting(record: &mut WorkerSteps, step: StepId, cause: &str, now: Timestamp) -> bool {
    let since = match record.steps.get(&step) {
        Some(WorkerStep::Waiting { since, last_refusal }) => {
            if last_refusal == cause {
                return false;
            }
            *since
        }
        Some(WorkerStep::Out { .. } | WorkerStep::HandedBack { .. }) | None => now,
    };
    record.steps.insert(
        step,
        WorkerStep::Waiting {
            since,
            last_refusal: cause.to_owned(),
        },
    );
    true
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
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
    next_step_with_paths(plan, record, requests, limit, &PathPatterns::default())
}

/// Selects an eligible step using the repository's worker path patterns.
#[must_use]
pub fn next_step_with_paths(
    plan: &Plan,
    record: &WorkerSteps,
    requests: &[TaskRequest],
    limit: u32,
    worker_paths: &PathPatterns,
) -> Option<StepId> {
    choose_step(plan, record, requests, limit, &BTreeSet::new(), worker_paths)
}

/// Applies the plan's eligibility rules after excluding steps owned by durable refusal or recovery state.
fn choose_step(
    plan: &Plan,
    record: &WorkerSteps,
    requests: &[TaskRequest],
    limit: u32,
    excluded: &BTreeSet<StepId>,
    worker_paths: &PathPatterns,
) -> Option<StepId> {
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
                && !excluded.contains(&step.id())
                && (step.doer() == Doer::Worker
                    || (!worker_paths.as_slice().is_empty()
                        && step.files().iter().all(|file| worker_paths.matches(file))))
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
    let instructions = step
        .note()
        .lines()
        .filter(|line| !["By:", "For:", "After:"].iter().any(|prefix| line.starts_with(prefix)))
        .collect::<Vec<_>>()
        .join("\n");
    StepRequestText {
        goal: format!("Step {} of item {item_title}: {}", step.id(), step.title()),
        workdir: worktree.to_path_buf(),
        steps: if instructions.trim().is_empty() {
            step.title().to_owned()
        } else {
            instructions
        },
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
    if let Some(request) = requests.iter().filter(|r| r.step == Some(step)).max_by_key(|r| r.id) {
        return match request.status {
            RequestStatus::Failed => Some(HandBack::TriesFailed),
            RequestStatus::Queued
            | RequestStatus::Starting
            | RequestStatus::Running
            | RequestStatus::Done
            | RequestStatus::Unclear => None,
        };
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
