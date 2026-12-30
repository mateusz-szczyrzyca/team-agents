//! The questions page `/questions` and its menu badge: the questions files of the teams, unanswered ones first.
//! Parsed unanswered files offer answer forms; source text goes through the escaping builder.

use std::cmp::Reverse;
use std::num::NonZeroU32;
use std::path::Path;

use agent_core::ids::{TaskId, TeamId};
use agent_core::local_time::Zone;
use agent_core::questions::{MAX_QUESTIONS_BYTES, QuestionsFile};
use agent_core::state::{Question, State, Team, Timestamp};
use tokio::io::AsyncReadExt;

use crate::closed::is_closed;
use crate::html::{Html, Markup};
use crate::when;

/// One questions file the page may list: the question of a member of a team, with its team and task.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Candidate<'a> {
    /// The team the task works in.
    team: &'a Team,
    /// The task that was asked.
    task: &'a TaskId,
    /// The question as the state records it.
    question: &'a Question,
}

/// One questions file on the page, with its answer state as the file says it.
#[derive(Debug, Clone)]
pub(crate) struct Row {
    /// The team of the task.
    team: TeamId,
    /// The task that was asked.
    task: TaskId,
    /// The number of the questions file.
    number: NonZeroU32,
    /// When the questions were put to the human.
    asked_at: Timestamp,
    /// Whether the file ends with the `ANSWERED` marker.
    answered: bool,
    /// The text of the file; `None` when it cannot be read or is over the size limit.
    text: Option<String>,
}

impl Row {
    /// The team of the task.
    pub(crate) const fn team(&self) -> &TeamId {
        &self.team
    }

    /// The task that was asked.
    pub(crate) const fn task(&self) -> &TaskId {
        &self.task
    }

    /// The number of the questions file.
    pub(crate) const fn number(&self) -> NonZeroU32 {
        self.number
    }

    /// When the questions were put to the human.
    pub(crate) const fn asked_at(&self) -> Timestamp {
        self.asked_at
    }

    /// Whether the file ends with the `ANSWERED` marker.
    pub(crate) const fn answered(&self) -> bool {
        self.answered
    }

    /// The text of the file; `None` when it cannot be read or is over the size limit.
    pub(crate) fn text(&self) -> Option<&str> {
        self.text.as_deref()
    }
}

/// How long a closed team's questions stay on the page after they were asked.
const CLOSED_WINDOW: time::Duration = time::Duration::days(7);

/// The questions the page lists: every question of a team that is not closed, and those of closed teams asked in the
/// last seven days before `now`. `None` for `now` (the clock is unreadable) lists only the teams that are not closed.
pub(crate) fn candidates(state: &State, now: Option<Timestamp>) -> Vec<Candidate<'_>> {
    let since = now.map(|now| now.as_utc() - CLOSED_WINDOW);
    let mut listed = Vec::new();
    for team in state.teams() {
        let closed = is_closed(team);
        if closed && since.is_none() {
            continue;
        }
        let members = team
            .crew()
            .roster()
            .into_iter()
            .map(|(_, member)| member)
            .chain(team.reviewers().iter());
        for member in members {
            for question in member.questions() {
                if closed && since.is_some_and(|since| question.asked_at().as_utc() < since) {
                    continue;
                }
                listed.push(Candidate {
                    team,
                    task: member.task(),
                    question,
                });
            }
        }
    }
    listed
}

/// The row of a candidate: answered when the file's text ends with the `ANSWERED` marker. The state decides when
/// `text` is `None` (the file cannot be read or is over the size limit) or when the parser refuses the text.
pub(crate) fn row(candidate: Candidate<'_>, text: Option<&str>) -> Row {
    let answered = match text.map(QuestionsFile::parse) {
        Some(Ok(file)) => file.is_answered(),
        // The parser's reason is not shown: the state's answer is the specified fallback, and a test covers it.
        Some(Err(_)) | None => !candidate.question.is_open(),
    };
    Row {
        team: candidate.team.id().clone(),
        task: candidate.task.clone(),
        number: candidate.question.number(),
        asked_at: candidate.question.asked_at(),
        answered,
        text: text.map(str::to_owned),
    }
}

/// Puts the unanswered rows first and then the answered ones; each group has its newest question first.
pub(crate) fn ordered(rows: &mut [Row]) {
    rows.sort_by_key(|row| (row.answered, Reverse(row.asked_at)));
}

/// The number of rows whose questions are not answered.
pub(crate) fn unanswered(rows: &[Row]) -> usize {
    rows.iter().filter(|row| !row.answered).count()
}

/// The questions page: its heading, then the list of [`list_markup`].
pub(crate) fn page_markup(rows: &[Row], zone: Zone, now: Option<Timestamp>) -> Markup {
    let mut html = Html::new();
    html.raw("<h1>").text("Questions").raw("</h1>");
    html.trusted(&list_markup(rows, zone, now));
    html.finish()
}

/// The list of the questions page: one article per file, forms for parsed unanswered questions and escaped source
/// details. htmx reloads it from its fragment on each state change; an open form keeps what is typed in it, because its
/// slot is preserved across the reload while the file stays unanswered.
pub(crate) fn list_markup(rows: &[Row], zone: Zone, now: Option<Timestamp>) -> Markup {
    let mut html = Html::new();
    html.raw(
        "<section id=\"questions-list\" hx-get=\"/fragment/questions-list\" hx-trigger=\"sse:state\" \
         hx-swap=\"outerHTML\">",
    );
    if rows.is_empty() {
        html.raw("<p>")
            .text("No questions are waiting for the human, and no team closed in the last week asked any.")
            .raw("</p>");
    }
    for row in rows {
        render_row(&mut html, row, zone, now);
    }
    html.raw("</section>");
    html.finish()
}

/// One questions file: its task, team, number, time and status, then its text.
fn render_row(html: &mut Html, row: &Row, zone: Zone, now: Option<Timestamp>) {
    let status = if row.answered { "answered" } else { "unanswered" };
    html.raw("<article class=\"question\" data-answered=\"")
        .raw(if row.answered { "true" } else { "false" })
        .raw("\"><p><a href=\"/task/")
        .attr(row.task.as_str())
        .raw("\">")
        .text(row.task.as_str())
        .raw("</a> · <a href=\"/team/")
        .attr(row.team.as_str())
        .raw("\">")
        .text(row.team.as_str())
        .raw("</a> · questions ")
        .text(&row.number.to_string())
        .raw(" · ")
        .text(&when::shown(zone, row.asked_at, now))
        .raw(" · ")
        .text(status)
        .raw("</p>");
    let parsed = row.text.as_deref().map(QuestionsFile::parse);
    let form = match parsed {
        Some(Ok(ref file)) if !row.answered => {
            // The slot's id names the file, so htmx keeps the form, with what is typed in it, across list reloads
            // until the file is answered and the slot is no longer sent.
            html.raw("<div id=\"answer-")
                .attr(row.task.as_str())
                .raw("-")
                .attr(&row.number.to_string())
                .raw("\" hx-preserve=\"true\">");
            html.trusted(&crate::answer_form::render(
                row.task.as_str(),
                row.number,
                file,
                None,
                None,
            ));
            html.raw("</div>");
            true
        }
        Some(Err(_)) if !row.answered => {
            html.raw("<p>")
                .text(&format!("Answer it with agent answer {}.", row.task))
                .raw("</p>");
            false
        }
        Some(Ok(_) | Err(_)) | None => false,
    };
    let open = if row.answered || form {
        "<details>"
    } else {
        "<details open>"
    };
    html.raw(open).raw("<summary>").text("Questions file").raw("</summary>");
    match &row.text {
        Some(text) => {
            html.raw("<pre>").text(text).raw("</pre>");
        }
        None => {
            html.raw("<p>")
                .text("The file cannot be read or is larger than the limit, so its text is not shown.")
                .raw("</p>");
        }
    }
    html.raw("</details></article>");
}

/// The menu badge with the number of unanswered files; hidden when there is none. It reloads on the state's change and
/// on load, and keeps those attributes when it is swapped.
pub(crate) fn badge_markup(rows: &[Row]) -> Markup {
    let count = unanswered(rows);
    let mut html = Html::new();
    html.raw("<span id=\"questions-badge\" data-count=\"")
        .text(&count.to_string())
        .raw("\"");
    if count == 0 {
        html.raw(" hidden");
    }
    html.raw(" hx-get=\"/fragment/questions-badge\" hx-trigger=\"load, sse:state\" hx-swap=\"outerHTML\">");
    if count > 0 {
        html.text(&count.to_string());
    }
    html.raw("</span>");
    html.finish()
}

/// The rows of the page for `state`: the candidates of [`candidates`] with their files read, ordered by [`ordered`].
pub(crate) async fn load(state: &State, now: Option<Timestamp>) -> Vec<Row> {
    let mut rows = Vec::new();
    for candidate in candidates(state, now) {
        let text = read_bounded(candidate.question.file().as_path()).await;
        rows.push(row(candidate, text.as_deref()));
    }
    ordered(&mut rows);
    rows
}

/// The text of a questions file, or `None` when it cannot be read as UTF-8 text or is over the parser's size limit.
async fn read_bounded(path: &Path) -> Option<String> {
    // A file that cannot be opened is shown as unreadable; the state's answer still decides the row.
    let Ok(file) = tokio::fs::File::open(path).await else {
        return None;
    };
    // One byte past the limit tells an oversized file from one exactly at it.
    let mut text = String::new();
    let limit = u64::try_from(MAX_QUESTIONS_BYTES).ok()?.saturating_add(1);
    match file.take(limit).read_to_string(&mut text).await {
        Ok(_) => {}
        Err(_) => return None,
    }
    (text.len() <= MAX_QUESTIONS_BYTES).then_some(text)
}

#[cfg(test)]
mod tests;
