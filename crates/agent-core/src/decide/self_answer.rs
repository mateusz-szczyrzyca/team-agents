//! Evidence that a run touched its own questions file after the questions were asked.

use std::path::Path;

use crate::{cli::ActivityEvent, history::Step, ids::RunId, state::Timestamp};

/// Maximum number of Unicode characters retained as evidence for the human.
const EVIDENCE_CHARACTERS: usize = 200;

/// A recorded step that may have answered a run's own questions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelfAnswer {
    /// The run that performed the step.
    pub run: RunId,
    /// When the step was recorded.
    pub at: Timestamp,
    /// The file path, command line or tool summary, limited to 200 characters.
    pub evidence: String,
}

/// Returns the first recorded write of `file` at or after `since`, in input order.
///
/// Reading the file is never a write event. A one-line shell command that names the file only in commands that read it
/// does not count: `grep`, `rg` (without `--pre`), `head`, `tail`, `wc`, or `sed -n` whose scripts only print by line or
/// pattern address, called by their bare names, each piped only into such readers. Unquoted descriptor duplications
/// (`2>&1`, `>&2`) and redirections to `/dev/null` (`2>/dev/null`, `>/dev/null`) do not count as `>`, and `cd` is
/// accepted as a command. A line still counts when it has a newline, any other `>`, `tee`, `$(`, `<(`, a backquote, an
/// unquoted `(` or `)`, a `$` or `{` expansion in any word, or any command outside a fixed list of programs and
/// builtins that cannot change what a later name runs (`git`, `ls`, `cat`, `echo`, `test`, ...): an assignment,
/// `export`, `printf -v`, `read`, `for` and every other builtin or keyword count,
/// and so does `test` or `[` with `-v` (bash's `test -v a[PATH=1]` assigns through the subscript).
/// Any other command (including `cat`) or tool summary naming the full path or its last two components counts: a false
/// refusal only asks the human again, whereas a missed write lets an agent through.
#[must_use]
pub fn written_by_a_run(steps: &[Step], file: &Path, since: Timestamp) -> Option<SelfAnswer> {
    let suffix = file
        .parent()
        .and_then(Path::file_name)
        .zip(file.file_name())
        .map(|(task, name)| Path::new(task).join(name));

    steps.iter().filter(|step| step.at >= since).find_map(|step| {
        let evidence = match &step.event {
            ActivityEvent::FileEdit { path } => (Path::new(path) == file
                || suffix.as_ref().is_some_and(|tail| Path::new(path).ends_with(tail)))
            .then_some(path.as_str()),
            ActivityEvent::Command(line) => {
                // Command text is UTF-8, so a non-UTF-8 path cannot appear in it verbatim.
                let full = file.to_str().filter(|path| !path.is_empty());
                let tail = suffix.as_ref().and_then(|path| path.to_str());
                (mentions_file(line, full, tail) && !reader::reads_only(line, |text| mentions_file(text, full, tail)))
                    .then_some(line.as_str())
            }
            ActivityEvent::ToolCall { summary: line, .. } => {
                // Tool summary text is UTF-8, so a non-UTF-8 path cannot appear in it verbatim.
                let full = file.to_str().filter(|path| !path.is_empty());
                let tail = suffix.as_ref().and_then(|path| path.to_str());
                mentions_file(line, full, tail).then_some(line.as_str())
            }
            ActivityEvent::Text(_)
            | ActivityEvent::BusCall { .. }
            | ActivityEvent::Error(_)
            | ActivityEvent::Info(_)
            | ActivityEvent::Ended { .. }
            | ActivityEvent::Control { .. } => None,
        }?;
        Some(SelfAnswer {
            run: step.run.clone(),
            at: step.at,
            evidence: evidence.chars().take(EVIDENCE_CHARACTERS).collect(),
        })
    })
}

/// Whether `text` mentions `full` or `tail`.
fn mentions_file(text: &str, full: Option<&str>, tail: Option<&str>) -> bool {
    full.is_some_and(|path| text.contains(path)) || tail.is_some_and(|path| text.contains(path))
}

mod reader;

#[cfg(test)]
mod tests;
