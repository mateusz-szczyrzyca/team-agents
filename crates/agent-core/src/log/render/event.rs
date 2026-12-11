//! What a step says, as one piece of text: the part of a line of `agent log` after its time, which the story of a round
//! and `agent debug` show too.

#[cfg(test)]
mod tests;

use std::num::NonZeroU32;
use std::time::Duration;

use crate::cli::{ActivityEvent, CallOutcome, CallResult};
use crate::protocol::Client;

/// How much of a step the text shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Detail {
    /// What the log shows by default: a message of the agent as its first line, a step as one line that is cut only
    /// above [`LINE_LIMIT`].
    Brief,
    /// `--full`: nothing is cut or left out.
    Full,
}

/// The longest a step's text is before it is cut, in characters.
pub const LINE_LIMIT: usize = 2000;

/// How many characters of the call a result names the brief text shows.
const LABEL_LIMIT: usize = 80;

/// How many characters of a message the brief text keeps: its first line, cut here.
const MESSAGE_LIMIT: usize = 120;

/// The mark that ends a message cut to its first line.
const MESSAGE_CUT_MARK: &str = "…";

/// The text of `event`: the kind of step and what it says, on one line (a message with [`Detail::Full`] is the one
/// exception: it keeps its own lines). A result tells how its call ended and which call it was.
#[must_use]
pub fn event_text(event: &ActivityEvent, detail: Detail) -> String {
    let (kind, text) = match event {
        ActivityEvent::Text(text) => return message(text, detail),
        ActivityEvent::Command(text) => ("command: ", one_line(text, detail)),
        ActivityEvent::FileEdit { path } => ("file edit: ", one_line(path, detail)),
        ActivityEvent::BusCall { tool, arguments } => ("bus call: ", one_line(&format!("{tool} {arguments}"), detail)),
        ActivityEvent::ToolCall { name, summary } => ("tool call: ", one_line(&format!("{name} {summary}"), detail)),
        ActivityEvent::Error(text) => ("error: ", one_line(text, detail)),
        ActivityEvent::Info(text) => ("info: ", one_line(text, detail)),
        ActivityEvent::Control { action, by } => ("control: ", format!("{action} {}", client(by, detail))),
        ActivityEvent::Ended { call, label, result } => ("result: ", result_text(*call, label, result, detail)),
    };
    format!("{kind}{text}")
}

/// A message of the agent: its first line, cut after [`MESSAGE_LIMIT`] characters and marked when it was cut or had more
/// lines, or the whole message.
fn message(text: &str, detail: Detail) -> String {
    if detail == Detail::Full {
        return text.to_owned();
    }
    let first = text.lines().next().unwrap_or_default();
    let mut shown: String = first.chars().take(MESSAGE_LIMIT).collect();
    if text.lines().count() > 1 || first.chars().count() > MESSAGE_LIMIT {
        shown.push_str(MESSAGE_CUT_MARK);
    }
    shown
}

/// `text` on one line: its line breaks shown as `\n` and `\r`; above [`LINE_LIMIT`] characters it is cut and says how
/// many were left out, unless the detail is [`Detail::Full`].
fn one_line(text: &str, detail: Detail) -> String {
    let escaped = text.replace('\r', "\\r").replace('\n', "\\n");
    let total = escaped.chars().count();
    if detail == Detail::Full || total <= LINE_LIMIT {
        return escaped;
    }
    let shown: String = escaped.chars().take(LINE_LIMIT).collect();
    format!("{shown}… ({} characters left out)", total.saturating_sub(LINE_LIMIT))
}

/// Who used a control, in words.
fn client(client: &Client, detail: Detail) -> String {
    match client {
        Client::Cli => "from the terminal".to_owned(),
        Client::Dashboard { login } => format!("through the dashboard as {}", one_line(login.as_str(), detail)),
        Client::Run { task } => format!("from a run of {task}"),
    }
}

/// How a call ended: `exit 0`, `ok` or `failed, exit 101: first line of the error`, how long it took, and the call: the
/// number of its step and what it was. The label is whole in the history; here it is cut after [`LABEL_LIMIT`]
/// characters unless the detail is [`Detail::Full`].
fn result_text(call: NonZeroU32, label: &str, result: &CallResult, detail: Detail) -> String {
    let status = match (result.outcome, result.exit_code) {
        (CallOutcome::Ok, Some(code)) => format!("exit {code}"),
        (CallOutcome::Ok, None) => "ok".to_owned(),
        (CallOutcome::Failed, Some(code)) => format!("failed, exit {code}"),
        (CallOutcome::Failed, None) => "failed".to_owned(),
    };
    let mut text = status;
    if let Some(duration) = result.duration {
        text.push_str(" in ");
        text.push_str(&duration_text(duration));
    }
    if let Some(failure) = &result.failure {
        text.push_str(": ");
        text.push_str(&one_line(failure, detail));
    }
    if !label.is_empty() {
        text.push_str(" — #");
        text.push_str(&call.to_string());
        text.push(' ');
        text.push_str(&call_label(label, detail));
    }
    text
}

/// The label of a call on one line: whole with [`Detail::Full`], else cut after [`LABEL_LIMIT`] characters with the
/// number left out.
fn call_label(label: &str, detail: Detail) -> String {
    let escaped = label.replace('\r', "\\r").replace('\n', "\\n");
    let total = escaped.chars().count();
    if detail == Detail::Full || total <= LABEL_LIMIT {
        return one_line(&escaped, detail);
    }
    let shown: String = escaped.chars().take(LABEL_LIMIT).collect();
    format!("{shown}… ({} characters left out)", total.saturating_sub(LABEL_LIMIT))
}

/// A duration as `250ms` below a second and as seconds with one decimal from there.
fn duration_text(duration: Duration) -> String {
    let millis = duration.as_millis();
    if millis < 1000 {
        return format!("{millis}ms");
    }
    format!("{}.{}s", millis / 1000, millis % 1000 / 100)
}
