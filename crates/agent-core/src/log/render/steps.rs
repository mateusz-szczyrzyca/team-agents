//! A step's line in the daemon log: what the agent did, and who ran it.

#[cfg(test)]
mod tests;

use super::event::{Detail, event_text};
use crate::history::{RunStart, Step};
use crate::ids::AgentName;
use crate::local_time::Zone;

/// Longest text a step's line shows, in characters; a longer one is cut and ends with [`CUT_MARK`].
const MAX_TEXT_CHARS: usize = 120;

/// The mark that ends a text the line cut.
const CUT_MARK: &str = "…";

/// The line of `step` that `agent log` prints as text: the time, the step as `kind: what` in its first line, cut,
/// and the name of its agent when more than one is followed. `run` names the step's agent and task when the history
/// knows its start.
#[must_use]
pub fn step_line(step: &Step, run: Option<&RunStart>, followed: &[AgentName]) -> String {
    step_line_in(step, run, followed, &Zone::Utc)
}

/// The line of `step` as [`step_line`] writes it, with its time in `zone`.
#[must_use]
pub fn step_line_in(step: &Step, run: Option<&RunStart>, followed: &[AgentName], zone: &Zone) -> String {
    step_line_with(step, run, followed, zone, Detail::Brief)
}

/// The line of `step` as [`step_line_in`] writes it, with as much of the step as `detail` says.
#[must_use]
pub fn step_line_with(
    step: &Step,
    run: Option<&RunStart>,
    followed: &[AgentName],
    zone: &Zone,
    detail: Detail,
) -> String {
    let mut line = zone.stamp(step.at);
    line.push(' ');
    if followed.len() > 1
        && let Some(name) = run.map(|run| run.agent.name.as_str())
    {
        line.push_str(&value(name));
        line.push(' ');
    }
    line.push_str(&event_text(&step.event, detail));
    line
}

/// `text` on one line, cut after [`MAX_TEXT_CHARS`] characters with [`CUT_MARK`] when it was longer or had more lines.
fn value(text: &str) -> String {
    let (first, rest) = match text.split_once('\n') {
        Some((first, rest)) => (first, rest),
        None => (text, ""),
    };
    let first = first.strip_suffix('\r').unwrap_or(first);
    let mut shown: String = first.chars().take(MAX_TEXT_CHARS).collect();
    if !rest.is_empty() || first.chars().count() > MAX_TEXT_CHARS {
        shown.push_str(CUT_MARK);
    }
    shown
}
