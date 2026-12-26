//! The lines of `agent status <task>` that tell the commit guard did not hold in the last run of the task.

use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::num::NonZeroUsize;
use std::path::Path;

use agent_core::ids::{RunId, TaskId};
use agent_runtime::history::Reader;
use agent_runtime::process::error_chain;
use agent_runtime::store::Home;

/// How many bypassed commits the line names before it ends in dots.
const COMMITS_SHOWN: usize = 3;

#[cfg(test)]
mod tests;

/// The guard lines of the newest run of `task`: empty when that run left no note, the task has no run, or the history
/// cannot be read (the `context:` line says that).
#[must_use]
pub(crate) fn lines(home: &Home, task: &TaskId) -> String {
    match newest_run(home, task) {
        Ok(Some(run)) => lines_of_run(home, task, &run),
        Ok(None) => String::new(),
        // No note is known when the history cannot be read, and the `context:` line says so already.
        Err(error) => {
            tracing::debug!(error = %error_chain(&error), "the history cannot say which run is the newest");
            String::new()
        }
    }
}

/// The newest run of `task` in the history; `None` when it has none.
///
/// # Errors
/// [`agent_runtime::history::ReadError`] when the history cannot be read.
pub(super) fn newest_run(home: &Home, task: &TaskId) -> Result<Option<RunId>, agent_runtime::history::ReadError> {
    let reader = Reader::open(&home.history_file())?;
    let newest = reader.newest_runs_of_task(task, NonZeroUsize::MIN)?;
    Ok(newest.runs.last().map(|row| row.start.value.run.clone()))
}

/// The guard lines of the run `run` of `task`, from the notes in its run directory: the `off` line, then the
/// `bypassed` line. A note that cannot be read is said on its line.
#[must_use]
pub(crate) fn lines_of_run(home: &Home, task: &TaskId, run: &RunId) -> String {
    let off = match read_note(&home.commit_guard_off_file(task, run)) {
        Ok(Some(text)) => off_line(&text),
        Ok(None) => String::new(),
        Err(error) => unreadable_line("off", &error),
    };
    let bypassed = match read_note(&home.commit_guard_bypassed_file(task, run)) {
        Ok(Some(text)) => bypassed_line(&text),
        Ok(None) => String::new(),
        Err(error) => unreadable_line("bypassed", &error),
    };
    format!("{off}{bypassed}")
}

/// The text of the note at `path`; `None` when there is no note.
///
/// # Errors
/// [`io::Error`] when the file exists and cannot be read.
fn read_note(path: &Path) -> Result<Option<String>, io::Error> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// The line that says the note `which` could not be read, with the cause.
fn unreadable_line(which: &str, error: &io::Error) -> String {
    format!(
        "commit guard: the {which} note of the last run cannot be read ({})\n",
        error_chain(error)
    )
}

/// The line for the `commit-guard-off` note: line 1 of the note is the reason, line 2 the detail when there is one.
fn off_line(text: &str) -> String {
    let mut lines = text.lines();
    let reason = lines.next().unwrap_or_default().trim();
    match lines.next().map(str::trim).filter(|detail| !detail.is_empty()) {
        Some(detail) => format!("commit guard: off in the last run ({reason}: {detail})\n"),
        None => format!("commit guard: off in the last run ({reason})\n"),
    }
}

/// The line for the `commit-guard-bypassed` note, whose lines are `<short sha> <path>`: the number of commits, then at
/// most [`COMMITS_SHOWN`] of them with their paths.
fn bypassed_line(text: &str) -> String {
    let entries: Vec<&str> = text.lines().map(str::trim).filter(|line| !line.is_empty()).collect();
    let commits: BTreeSet<&str> = entries
        .iter()
        .filter_map(|entry| entry.split_whitespace().next())
        .collect();
    if commits.is_empty() {
        return String::new();
    }
    let mut shown: Vec<&str> = Vec::new();
    let mut seen: Vec<&str> = Vec::new();
    for entry in &entries {
        let Some(sha) = entry.split_whitespace().next() else {
            continue;
        };
        if !seen.contains(&sha) {
            if seen.len() == COMMITS_SHOWN {
                break;
            }
            seen.push(sha);
        }
        shown.push(entry);
    }
    let dots = if commits.len() > COMMITS_SHOWN { ", ..." } else { "" };
    format!(
        "commit guard: {} commit(s) past the guard in the last run: {}{dots}\n",
        commits.len(),
        shown.join(", ")
    )
}
