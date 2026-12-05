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
/// Reading the file is never a write event. A shell command whose segments (split on `;`, `&&`, `||`, `|`) name the file
/// only as an argument of `grep`, `rg`, `head`, `tail`, `wc`, or `sed -n` without `-i`, on a line with no `>` and no
/// `tee`, does not count. Any other command (including `cat`) or tool summary naming the full path or its last two
/// components counts: a false refusal only asks the human again, whereas a missed write lets an agent through.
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
                (mentions_file(line, full, tail) && !is_read_only_command(line, full, tail)).then_some(line.as_str())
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

/// The executable name of `token`, stripping any leading directory path.
fn command_name(token: &str) -> &str {
    token.rsplit_once('/').map_or(token, |(_, name)| name)
}

/// Whether `line` only names the questions file as an argument of a read-only command, with no `>`, `tee`, or command
/// substitution.
fn is_read_only_command(line: &str, full: Option<&str>, tail: Option<&str>) -> bool {
    if line.contains('>') || line.contains("$(") || line.contains('`') {
        return false;
    }
    let segments = split_segments(line);
    if segments
        .iter()
        .any(|segment| segment.split_whitespace().any(|word| command_name(word) == "tee"))
    {
        return false;
    }
    segments
        .iter()
        .filter(|segment| mentions_file(segment, full, tail))
        .all(|segment| is_read_only_segment(segment))
}

/// Whether `segment` is a read-only command (`grep`, `rg`, `head`, `tail`, `wc`, or `sed -n` without `-i`).
fn is_read_only_segment(segment: &str) -> bool {
    let mut words = segment.split_whitespace();
    let Some(first) = words.next() else {
        return false;
    };
    match command_name(first) {
        "grep" | "rg" | "head" | "tail" | "wc" => true,
        "sed" => is_read_only_sed(words),
        _ => false,
    }
}

/// Whether the arguments of `sed` include `-n` (`--quiet` / `--silent`) and do not include `-i` (`--in-place`).
fn is_read_only_sed<'a>(mut args: impl Iterator<Item = &'a str>) -> bool {
    let mut has_n = false;
    let mut has_i = false;
    while let Some(arg) = args.next() {
        if arg == "--" {
            break;
        }
        if arg == "--quiet" || arg == "--silent" {
            has_n = true;
        } else if arg == "--in-place" || arg.starts_with("--in-place=") {
            has_i = true;
        } else if let Some(flags) = arg.strip_prefix('-').filter(|rest| !rest.starts_with('-')) {
            let mut takes_next = false;
            for ch in flags.chars() {
                match ch {
                    'n' => has_n = true,
                    'i' => {
                        has_i = true;
                        break;
                    }
                    'e' | 'f' => {
                        takes_next = flags.ends_with(ch);
                        break;
                    }
                    _ => {}
                }
            }
            if takes_next {
                args.next();
            }
        }
    }
    has_n && !has_i
}

/// Splits a shell command line into segments on `;`, `&&`, `||`, `|` and newlines, respecting single and double quotes.
fn split_segments(line: &str) -> Vec<String> {
    let mut segments = Vec::new();
    let mut current = String::new();
    let mut chars = line.chars().peekable();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;

    while let Some(ch) = chars.next() {
        if escaped {
            current.push(ch);
            escaped = false;
            continue;
        }
        if in_single {
            if ch == '\'' {
                in_single = false;
            }
            current.push(ch);
            continue;
        }
        if in_double {
            if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double = false;
            }
            current.push(ch);
            continue;
        }
        match ch {
            '\\' => {
                escaped = true;
                current.push(ch);
            }
            '\'' => {
                in_single = true;
                current.push(ch);
            }
            '"' => {
                in_double = true;
                current.push(ch);
            }
            ';' | '\n' => {
                segments.push(std::mem::take(&mut current));
            }
            '|' => {
                if chars.peek() == Some(&'|') {
                    chars.next();
                }
                segments.push(std::mem::take(&mut current));
            }
            '&' if chars.peek() == Some(&'&') => {
                chars.next();
                segments.push(std::mem::take(&mut current));
            }
            _ => current.push(ch),
        }
    }
    segments.push(current);
    segments
}

#[cfg(test)]
mod tests;
