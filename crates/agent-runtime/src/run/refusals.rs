//! The refusals of foreign merges a run's commit guard left as a note: the hook process that refuses a merge has no
//! log subscriber of its own (the daemon installs the only one), so it writes one `<merged> <base>` line per refusal
//! into the run's directory, and the daemon reads them back when the run's process is gone and logs them as
//! `commit_refused_foreign_merge`. Worker-file refusals follow the same boundary using JSON lines in
//! `commit-refused-worker-step.jsonl`, recorded as `commit_refused_worker_step`.

use std::str::FromStr;

use agent_core::decide::commit_guard::WorkerStepRefusal;
use agent_core::ids::{BranchName, InvalidBranchName, RunId, TaskId};
use agent_core::log::LogEvent;
use agent_core::state::{CommitId, InvalidCommitId};

use crate::process::error_chain;
use crate::store::Home;
use crate::text_file::read_text_file;

/// Logs one `commit_refused_foreign_merge` for every merge the commit guard of `task`'s `run` refused, from the note
/// its hook left in the run's directory: `task`, `run`, `merged` and `base` are the fields of each. A run that
/// refused nothing has no note and logs nothing; a note that cannot be read, or a line of it that holds no refusal,
/// is a warning with `git_call_failed` — the event a run's note files already use when one of them cannot be taken
/// (`docs/log.md`), and the line is not dropped unnoticed.
///
/// Called once, when the run's process is gone — also for a run that was cancelled: the note is written while the
/// run runs and read after the fact.
pub(super) async fn record_refused_merges(home: &Home, task: &TaskId, run: &RunId) {
    let path = home.commit_refused_foreign_merge_file(task, run);
    let note = match tokio::fs::read_to_string(&path).await {
        Ok(note) => note,
        // No note is the usual case — nothing was refused — and the run costs no record of its own for it.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
        // What exists but cannot be read is a fact about the run's files: the checks before the review still look
        // at every push, so this event only tells whoever reads the log that it cannot say what was refused here.
        Err(source) => {
            tracing::warn!(
                event = LogEvent::GitCallFailed.as_str(),
                task = %task,
                run = %run,
                error = %error_chain(&source),
                "the refusals the commit guard of the run noted cannot be read back"
            );
            return;
        }
    };
    for line in note.lines().filter(|line| !line.is_empty()) {
        match refusal_of(line) {
            Ok((merged, base)) => tracing::warn!(
                event = LogEvent::CommitRefusedForeignMerge.as_str(),
                task = %task,
                run = %run,
                merged = %merged.as_str(),
                base = %base.as_str(),
                "a merge that would have brought in a commit of another item was refused"
            ),
            Err(source) => tracing::warn!(
                event = LogEvent::GitCallFailed.as_str(),
                task = %task,
                run = %run,
                error = %error_chain(&source),
                "a line of the run's refusal note holds no refusal"
            ),
        }
    }
}

/// The refusal one line of the note holds: the commit the merge would have brought in, and the base branch that may
/// be merged instead.
///
/// # Errors
/// [`NoteLineError`] when the line is not `<merged> <base>`, or a value of it is no commit or no branch.
fn refusal_of(line: &str) -> Result<(CommitId, BranchName), NoteLineError> {
    let trimmed = line.trim();
    let words = trimmed.split_whitespace().collect::<Vec<_>>();
    let [merged, base, ..] = words.as_slice() else {
        return Err(NoteLineError::Shape {
            line: trimmed.to_owned(),
        });
    };
    let merged = CommitId::from_str(merged).map_err(|source| NoteLineError::Commit {
        raw: (*merged).to_owned(),
        source,
    })?;
    let base = BranchName::from_str(base).map_err(|source| NoteLineError::Branch {
        raw: (*base).to_owned(),
        source,
    })?;
    Ok((merged, base))
}

/// Why a line of the refusal note holds no refusal the daemon can log.
#[derive(Debug, thiserror::Error)]
enum NoteLineError {
    /// The line is not a `<merged> <base>` pair of values.
    #[error("the line {line:?} is no `<merged> <base>` refusal")]
    Shape {
        /// The line, trimmed, as it was found.
        line: String,
    },
    /// The first value is no commit ID.
    #[error("{raw:?} is no commit")]
    Commit {
        /// The value that was found where the merged commit should be.
        raw: String,
        /// What makes it no commit ID: kept as the cause, not repeated in the message.
        source: InvalidCommitId,
    },
    /// The second value is no branch name.
    #[error("{raw:?} is no branch")]
    Branch {
        /// The value that was found where the base branch should be.
        raw: String,
        /// What makes it no branch name: kept as the cause, not repeated in the message.
        source: InvalidBranchName,
    },
}

#[cfg(test)]
mod tests;

/// Records worker-file refusals noted by the run's hook after the process has ended.
pub(super) async fn record_refused_worker_steps(home: &Home, task: &TaskId, run: &RunId) {
    let path = home.run_dir(task, run).join("commit-refused-worker-step.jsonl");
    let note = match read_text_file(&path, WORKER_NOTE_BYTES).await {
        Ok(Some(note)) => note.text,
        Ok(None) => return,
        Err(source) => {
            tracing::warn!(event = LogEvent::GitCallFailed.as_str(), task = %task, run = %run,
                error = %error_chain(&source), "cannot read the run's worker-file refusal note");
            return;
        }
    };
    for line in note.lines().filter(|line| !line.is_empty()) {
        match serde_json::from_str::<WorkerStepRefusal>(line) {
            Ok(refusal) => tracing::warn!(
                event = LogEvent::CommitRefusedWorkerStep.as_str(), task = %task, run = %run,
                step = %refusal.step, request = %format!("H{}", refusal.request.0), path = %refusal.path,
                "a commit changing a file of an outstanding worker step was refused"
            ),
            Err(source) => tracing::warn!(event = LogEvent::GitCallFailed.as_str(), task = %task,
                run = %run, error = %error_chain(&source),
                "a line of the run's worker-file refusal note holds no refusal"),
        }
    }
}

/// Maximum bytes read from a hook's worker-file refusal note.
const WORKER_NOTE_BYTES: usize = 1 << 20;
