//! Evidence that a run touched its own questions file after the questions were asked.

use std::path::Path;

use crate::{cli::ActivityEvent, history::Step, ids::RunId, state::Timestamp};

/// Maximum number of Unicode characters retained as evidence for the human.
const EVIDENCE_CHARACTERS: usize = 200;

/// The directory of `AGENTS_HOME` the human answers in (`records/<task>/questions-N.md`, #838).
const ANSWERS_DIR: &str = "records";

/// The directory of `AGENTS_HOME` a run writes its questions draft in (`tasks/<task>/questions-N.md`). The draft has
/// the answer file's last two components, but writing it is how a run asks, never an answer (#1100).
const DRAFTS_DIR: &str = "tasks";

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
/// does not count: `grep`, `cat`, `rg` (without `--pre`), `head`, `tail`, `wc`, or `sed -n` whose scripts only print by line or
/// pattern address, called by their bare names, each piped only into such readers. Unquoted descriptor duplications
/// (`2>&1`, `>&2`) and redirections to `/dev/null` (`2>/dev/null`, `>/dev/null`) do not count as `>`, and `cd` is
/// accepted as a command. A line still counts when it has a newline, any other `>`, `tee`, `$(`, `<(`, a backquote, an
/// unquoted `(` or `)`, a `$` or `{` expansion in any word, or any command outside a fixed list of programs and
/// builtins that cannot change what a later name runs (`git`, `ls`, `echo`, `test`, ...): an assignment,
/// `export`, `printf -v`, `read`, `for` and every other builtin or keyword count,
/// and so does `test` or `[` with `-v` (bash's `test -v a[PATH=1]` assigns through the subscript).
/// Any other command or tool summary naming the full path or its last two components counts: a false
/// refusal only asks the human again, whereas a missed write lets an agent through. For an answer file in `records/`,
/// the last two components count only where they are not the run's own draft `tasks/<task>/questions-N.md`.
#[must_use]
pub fn written_by_a_run(steps: &[Step], file: &Path, since: Timestamp) -> Option<SelfAnswer> {
    let suffix = file
        .parent()
        .and_then(Path::file_name)
        .zip(file.file_name())
        .map(|(task, name)| Path::new(task).join(name));
    let answers_in_records = file
        .parent()
        .and_then(Path::parent)
        .and_then(Path::file_name)
        .is_some_and(|dir| dir == ANSWERS_DIR);
    let draft = suffix
        .as_ref()
        .filter(|_| answers_in_records)
        .map(|tail| Path::new(DRAFTS_DIR).join(tail));
    // Command and tool summary text is UTF-8, so a non-UTF-8 path cannot appear in it verbatim.
    let names = Names {
        full: file.to_str().filter(|path| !path.is_empty()),
        tail: suffix.as_ref().and_then(|path| path.to_str()),
        draft: draft.is_some(),
    };

    steps.iter().filter(|step| step.at >= since).find_map(|step| {
        let evidence = match &step.event {
            ActivityEvent::FileEdit { path } => (Path::new(path) == file
                || suffix.as_ref().is_some_and(|tail| Path::new(path).ends_with(tail))
                    && !draft.as_ref().is_some_and(|draft| Path::new(path).ends_with(draft)))
            .then_some(path.as_str()),
            ActivityEvent::Command(line) => (names.mentioned_in(line)
                && !reader::reads_only(line, |text| names.mentioned_in(text)))
            .then_some(line.as_str()),
            ActivityEvent::ToolCall { summary: line, .. } => names.mentioned_in(line).then_some(line.as_str()),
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

/// The names of an answer file that a command line or a tool summary may mention.
struct Names<'a> {
    /// The whole path, when it is UTF-8.
    full: Option<&'a str>,
    /// Its last two components, `<task>/questions-N.md`.
    tail: Option<&'a str>,
    /// Whether the file is in `records/`, so `tasks/<tail>` names the run's own draft and not the file.
    draft: bool,
}

impl Names<'_> {
    /// Whether `text` mentions the whole path, or the last two components anywhere but as the run's own draft.
    fn mentioned_in(&self, text: &str) -> bool {
        self.full.is_some_and(|path| text.contains(path))
            || self.tail.is_some_and(|tail| {
                text.match_indices(tail).any(|(at, _)| {
                    // `match_indices` gives char boundaries, so the prefix always exists.
                    !(self.draft && text.get(..at).is_some_and(is_draft_prefix))
                })
            })
    }
}

/// Whether `before`, the text before a mention of `<task>/questions-N.md`, ends with the drafts' directory as a whole
/// path component (`tasks/`, `/home/x/tasks/`, `"tasks/`), not as the end of another name (`subtasks/`).
fn is_draft_prefix(before: &str) -> bool {
    before
        .strip_suffix('/')
        .and_then(|dir| dir.strip_suffix(DRAFTS_DIR))
        .is_some_and(|rest| {
            rest.chars()
                .next_back()
                .is_none_or(|c| !c.is_alphanumeric() && c != '_' && c != '-' && c != '.')
        })
}

mod reader;

#[cfg(test)]
mod tests;
