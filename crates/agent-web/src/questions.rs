//! The questions page `/questions` and its menu badge: the questions files of the teams, unanswered ones first.
//! Read-only; the text of a file goes through the escaping builder of this crate.

use std::num::NonZeroU32;

use agent_core::ids::{TaskId, TeamId};
use agent_core::local_time::Zone;
use agent_core::state::{Question, State, Team, Timestamp};
use agent_runtime::store::Home;

use crate::html::{Html, Markup};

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

/// The questions the page lists: every question of a team that is not closed, and those of closed teams asked in the
/// last seven days before `now`. `None` for `now` (the clock is unreadable) lists only the teams that are not closed.
pub(crate) fn candidates(state: &State, now: Option<Timestamp>) -> Vec<Candidate<'_>> {
    let _ = (state, now);
    Vec::new()
}

/// The row of a candidate: answered when the file's text says so, else when the state has the question answered.
/// `text` is `None` when the file cannot be read; then the state decides.
pub(crate) fn row(candidate: Candidate<'_>, text: Option<&str>) -> Row {
    let _ = text;
    Row {
        team: candidate.team.id().clone(),
        task: candidate.task.clone(),
        number: candidate.question.number(),
        asked_at: candidate.question.asked_at(),
        answered: false,
        text: None,
    }
}

/// Puts the unanswered rows first and then the answered ones; each group has its newest question first.
pub(crate) fn ordered(rows: &mut [Row]) {
    let _ = rows;
}

/// The number of rows whose questions are not answered.
pub(crate) fn unanswered(rows: &[Row]) -> usize {
    let _ = rows;
    0
}

/// The questions page: one `<details>` per file, open for an unanswered one, with the text as preformatted text.
pub(crate) fn page_markup(rows: &[Row], zone: Zone, now: Option<Timestamp>) -> Markup {
    let _ = (rows, zone, now);
    Html::new().finish()
}

/// The menu badge with the number of unanswered files; hidden when there is none. It reloads on the state's change.
pub(crate) fn badge_markup(rows: &[Row]) -> Markup {
    let _ = rows;
    Html::new().finish()
}

/// The rows of the page for `state`: the candidates of [`candidates`] with their files read from `home`, ordered by
/// [`ordered`].
pub(crate) async fn load(home: &Home, state: &State, now: Option<Timestamp>) -> Vec<Row> {
    let _ = (home, state, now);
    Vec::new()
}

#[cfg(test)]
mod tests;
