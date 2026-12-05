//! Unasked questions left behind when a run ends `DONE` or `SLEEPING`.
//!
//! When an agent writes its questions file — or a lead woken to relay the checks question finishes its relay run — and
//! ends with `DONE` or `SLEEPING` instead of `QUESTIONS`, the owner rewrites the run end to `QUESTIONS` so the human
//! is asked and any answers saved during the run are adopted.

use std::num::NonZeroU32;

use agent_core::ids::TaskId;
use agent_core::state::RunEnd;

use super::{Located, Owner};

/// Why a run that ended `DONE` or `SLEEPING` has an unasked question to put to the human.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Unasked {
    /// The lead was woken to relay the checks question, and that question is still not in the state.
    #[cfg_attr(not(test), expect(dead_code, reason = "RED stub; implemented in GREEN"))]
    Checks,
    /// The run wrote or changed an open questions file at the task's next question number.
    #[cfg_attr(not(test), expect(dead_code, reason = "RED stub; implemented in GREEN"))]
    File,
}

/// What a task's next questions file held when its run was planned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum AtStart {
    /// No file existed at the next question number when the run was planned.
    #[cfg_attr(not(test), expect(dead_code, reason = "RED stub; implemented in GREEN"))]
    Absent,
    /// A file existed and held this UTF-8 text when the run was planned.
    #[cfg_attr(not(test), expect(dead_code, reason = "RED stub; implemented in GREEN"))]
    Text(String),
    /// A file existed but could not be read as UTF-8 within the size limit when the run was planned.
    #[cfg_attr(not(test), expect(dead_code, reason = "RED stub; implemented in GREEN"))]
    Unreadable,
}

impl Owner {
    /// Snapshots `task`'s next questions file before its run is planned, so a stale file already on disk is not
    /// mistaken for one the run wrote.
    pub(super) async fn remember_questions_at_start(&mut self, _task: &TaskId) {}

    /// Checks whether a run of `task` that ended with `end` left an unasked checks question or an open questions file
    /// written or changed during the run.
    pub(super) async fn unasked_question(
        &mut self,
        _task: &TaskId,
        _located: &Located,
        _end: &RunEnd,
    ) -> Option<(NonZeroU32, Unasked)> {
        None
    }
}

#[cfg(test)]
mod tests;
