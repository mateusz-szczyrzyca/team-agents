//! A step's line in the daemon log: what the agent did, and who ran it.

#[cfg(test)]
mod tests;

use super::event::{Detail, event_text};
use crate::cli::ActivityEvent;
use crate::history::{RunStart, Step};
use crate::ids::AgentName;
use crate::local_time::Zone;

/// Longest text a step's line shows, in characters; a longer one is cut and ends with [`CUT_MARK`].
const MAX_TEXT_CHARS: usize = 120;

/// The mark that ends a text the line cut.
const CUT_MARK: &str = "…";

/// The line of `step` that `agent log` prints as text: the time, the step as `kind: what` on one line, cut only above
/// a large limit, and the name of its agent when more than one is followed. `run` names the step's agent and task when the history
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
    if is_call(&step.event) {
        line.push('#');
        line.push_str(&step.number.to_string());
        line.push(' ');
    }
    line.push_str(&event_text(&step.event, detail));
    line
}

/// The mark `#N` that names `step` when it is a command or a tool call, the steps a result can end; none for any other step.
#[cfg_attr(not(test), expect(dead_code, reason = "used by step_line_with in the next commit"))]
fn call_mark(_step: &Step) -> Option<String> {
    None
}

/// Whether `event` is a command or a tool call, the steps a result can end.
fn is_call(event: &ActivityEvent) -> bool {
    match event {
        ActivityEvent::Command(_)
        | ActivityEvent::FileEdit { .. }
        | ActivityEvent::BusCall { .. }
        | ActivityEvent::ToolCall { .. } => true,
        ActivityEvent::Text(_)
        | ActivityEvent::Ended { .. }
        | ActivityEvent::Error(_)
        | ActivityEvent::Info(_)
        | ActivityEvent::Control { .. } => false,
    }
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
