//! The refusals of foreign merges a run's commit guard left as a note: the hook process that refuses a merge has no
//! log subscriber of its own (the daemon installs the only one), so it writes one `<merged> <base>` line per refusal
//! into the run's directory, and the daemon reads them back when the run's process is gone and logs them as
//! `commit_refused_foreign_merge`.

use agent_core::ids::{RunId, TaskId};

use crate::store::Home;

/// Logs one `commit_refused_foreign_merge` for every merge the commit guard of `task`'s `run` refused, from the note
/// the hook left in the run's directory: `task`, `run`, `merged` and `base` are the fields of each. A run that
/// refused nothing has no note and logs nothing; a note that cannot be read or holds no refusal is a warning with
/// `git_call_failed`, the event the run's files already use when one of them cannot be taken (`docs/log.md`).
///
/// Called once, when the run's process is gone — also for a run that was cancelled: the note writes in while the
/// run runs, and is read after the fact.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the call of the runner lands with this function's tests in the next commit"
    )
)]
pub(super) async fn record_refused_merges(_home: &Home, _task: &TaskId, _run: &RunId) {}

#[cfg(test)]
mod tests;
