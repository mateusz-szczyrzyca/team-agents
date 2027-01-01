//! The teams' questions in the room: each questions file is an entry, its short form in the summary of a closed
//! `<details>`, the whole file with its verdicts after the arrow; a supervisor's answer, which the daemon records as an
//! action entry naming only the task and the number, is shown the same way with the questions it answered.

use std::num::NonZeroU32;

use agent_core::ids::SupervisorName;
use agent_core::questions::QuestionsFile;
use agent_core::state::{RoomEntry, RoomKind};

use super::View;
use crate::html::Html;
use crate::questions::Row;
use crate::when;

/// A supervisor's answer as the daemon's room action entry words it:
/// `supervisor:<name> answer <task> questions-<n>: <outcome>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct AnswerAction<'a> {
    /// The supervisor that answered.
    pub(super) supervisor: SupervisorName,
    /// The task whose questions it answered.
    pub(super) task: &'a str,
    /// The number of the questions file.
    pub(super) number: NonZeroU32,
    /// `accepted`, or the kind of the refusal (`refused`, `invalid`, ...).
    pub(super) outcome: &'a str,
}

/// The answer an action entry records, or `None` for any other entry, which is shown as it is.
pub(super) fn answer_action(entry: &RoomEntry) -> Option<AnswerAction<'_>> {
    if entry.kind != RoomKind::Action {
        return None;
    }
    let rest = entry.text.as_str().strip_prefix("supervisor:")?;
    let (supervisor, rest) = rest.split_once(" answer ")?;
    let (task, rest) = rest.split_once(" questions-")?;
    let (number, rest) = rest.split_once(": ")?;
    let outcome = rest.split_once(':').map_or(rest, |(kind, _message)| kind);
    Some(AnswerAction {
        supervisor: supervisor.parse().ok()?,
        task,
        number: number.parse().ok()?,
        outcome,
    })
}

/// The questions file of `task` and `number` among the view's questions.
fn file_of<'v>(view: &'v View<'_>, task: &str, number: NonZeroU32) -> Option<&'v Row> {
    view.questions
        .iter()
        .find(|row| row.task().as_str() == task && row.number() == number)
}

/// The first question's title and how many more the file has, as the summary shows them: `Title (+2 more)`.
fn titles(row: &Row) -> Option<String> {
    let file = QuestionsFile::parse(row.text()?).ok()?;
    let first = file.entries().first()?.title();
    Some(match file.entries().len() {
        1 => first.to_owned(),
        more => format!("{first} (+{} more)", more - 1),
    })
}

/// The whole file after the arrow, through the room's renderer, or the wording for a file that cannot be read.
fn body(html: &mut Html, row: Option<&Row>) {
    match row.and_then(Row::text) {
        Some(text) => {
            html.trusted(&crate::markdown::render(text));
        }
        None => {
            html.raw("<p class=\"empty\">")
                .text("The questions file cannot be read.")
                .raw("</p>");
        }
    }
}

/// A questions file as an entry: who asked, the number, the first title, `open` or `answered` (and by which
/// supervisor, when the room records its answer), then the file.
pub(super) fn render_question(html: &mut Html, view: &View<'_>, row: &Row) {
    let state = if row.answered() { "answered" } else { "open" };
    html.raw("<details class=\"room-entry room-question\" data-kind=\"question\" data-state=\"")
        .attr(state)
        .raw("\"><summary class=\"room-meta\"><span class=\"kind\">question</span> · <span class=\"from\">");
    html.text(&format!("{} of {}", row.task(), row.team()));
    html.raw("</span> · <span class=\"when\">")
        .text(&when::shown(view.zone, row.asked_at(), view.now))
        .raw("</span> · <span class=\"state\">")
        .text(state);
    let answer = view.entries().iter().rev().find_map(|entry| {
        answer_action(entry)
            .filter(|action| {
                action.outcome == "accepted" && action.task == row.task().as_str() && action.number == row.number()
            })
            .map(|action| (action.supervisor, entry.at))
    });
    if let Some((supervisor, at)) = answer {
        html.text(" by ");
        super::supervisor_wording(html, view, &supervisor);
        html.text(&format!(" {}", when::shown(view.zone, at, view.now)));
    }
    html.raw("</span><br><span class=\"title\">")
        .text(&format!("questions {}", row.number()));
    if let Some(titles) = titles(row) {
        html.text(&format!(": {titles}"));
    }
    html.raw("</span></summary>");
    body(html, Some(row));
    html.raw("</details>");
}

/// A supervisor's answer action as an entry: who answered which question, its first title and the outcome, then the
/// questions with their verdicts.
pub(super) fn render_answer(html: &mut Html, view: &View<'_>, entry: &RoomEntry, action: &AnswerAction<'_>) {
    let row = file_of(view, action.task, action.number);
    html.raw("<details class=\"room-entry room-answer\" data-kind=\"action\" data-author=\"supervisor:")
        .attr(action.supervisor.as_ref())
        .raw("\" data-id=\"")
        .attr(&entry.id.to_string())
        .raw("\"><summary class=\"room-meta\"><span class=\"kind\">answer</span> · <span class=\"from\">");
    super::supervisor_wording(html, view, &action.supervisor);
    html.text(&format!(" answered question {} of {}", action.number, action.task));
    if let Some(titles) = row.and_then(titles) {
        html.text(&format!(": {titles}"));
    }
    html.raw("</span> · <span class=\"when\">")
        .text(&when::shown(view.zone, entry.at, view.now))
        .raw("</span> · <span class=\"state\">")
        .text(action.outcome)
        .raw("</span></summary>");
    body(html, row);
    html.raw("</details>");
}

#[cfg(test)]
mod tests;
