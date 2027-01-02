//! The model actions on `/`: one row per running run, with its newest tool call from the history.

#[cfg(test)]
mod tests;

use std::cmp::Reverse;
use std::path::Path;

use agent_core::cli::{ActivityEvent, CallOutcome};
use agent_core::history::{RunStart, StepKind};
use agent_core::ids::TeamId;
use agent_core::local_time::Zone;
use agent_core::state::{State, Timestamp};
use agent_runtime::history::{LastToolCall, ReadError, Reader};
use agent_runtime::store::Home;

use crate::clock::{machine_zone, page_clock};
use crate::closed::is_closed;
use crate::html::{Html, Markup};
use crate::when::shown;

/// Longest text of a tool call or of its outcome shown on a row, in characters; a longer one is cut with [`CUT_MARK`].
const MAX_TEXT_CHARS: usize = 120;

/// The mark that ends a text the row cut.
const CUT_MARK: &str = "…";

/// The last action shown in place of a run with no tool call yet.
const STARTING: &str = "starting";
/// The label a command step starts with; the row writer puts what follows it in `<code class="command">`.
const COMMAND_LABEL: &str = "command: ";

/// A running run, as the row shows it.
#[derive(Debug)]
pub(crate) struct ActionRow {
    /// The run's start: its team, task, agent, role and rounds.
    pub(crate) start: RunStart,
    /// The newest tool call of the run, when it has made one.
    pub(crate) last: Option<LastAction>,
    /// The item of the run's newest round while that round is open; `None` otherwise.
    pub(crate) item: Option<String>,
}

/// What the last action shows, by kind: the row writer decides its markup from this alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LastKind {
    /// A command the model ran, cut to [`MAX_TEXT_CHARS`] characters; shown after [`COMMAND_LABEL`] in
    /// `<code class="command">`.
    Command(String),
    /// Any other step — file edit, bus call, tool call, text, error, info, or control — as its whole plain text.
    Other(String),
}

/// The newest tool call of a run and what the history says followed it.
///
/// `text` and `kind` are private and set together by [`LastAction::new`], so that the plain text always matches
/// what the row writer shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LastAction {
    /// When the call was seen.
    pub(crate) at: Timestamp,
    /// The call as `kind: what`, with `what` cut to [`MAX_TEXT_CHARS`] characters; built from `kind`.
    text: String,
    /// What the call shows, so the row writer can decide the markup.
    kind: LastKind,
    /// The outcome: `pending` when nothing followed, `error: <text>` when the next step is an error, else `no error`.
    pub(crate) result: String,
}

impl LastAction {
    /// The last action seen `at`, showing `kind`, with its `result`; its plain text is derived from `kind`.
    fn new(at: Timestamp, kind: LastKind, result: String) -> Self {
        let text = match &kind {
            LastKind::Command(command) => format!("{COMMAND_LABEL}{command}"),
            LastKind::Other(text) => text.clone(),
        };
        Self { at, text, kind, result }
    }
}

impl ActionRow {
    /// The moment the row shows: its last action's, or the run's start when it has no tool call yet.
    fn time(&self) -> Timestamp {
        self.last.as_ref().map_or(self.start.at, |last| last.at)
    }
}

/// The section for `/` and its fragment. Missing or unreadable history shows a line instead of failing the page.
pub(crate) async fn block(home: &Home, state: &State) -> Markup {
    block_of(home, state, None).await
}

/// The section for the page of `team` and its fragment: the running runs of that team only.
pub(crate) async fn team_block(home: &Home, state: &State, team: &TeamId) -> Markup {
    block_of(home, state, Some(team)).await
}

/// The address htmx asks again on `sse:tick`: the fragment of every open team, or of `team` alone.
fn fragment_url(team: Option<&TeamId>) -> String {
    team.map_or_else(
        || String::from("/fragment/current-actions"),
        |team| format!("/fragment/current-actions?team={team}"),
    )
}

/// The section of the open teams, or of `only` that team; see [`block`] and [`team_block`].
async fn block_of(home: &Home, state: &State, only: Option<&TeamId>) -> Markup {
    let url = fragment_url(only);
    let teams: Vec<TeamId> = state
        .teams()
        .iter()
        .filter(|team| !is_closed(team) && only.is_none_or(|only| team.id() == only))
        .map(|team| team.id().clone())
        .collect();
    let path = home.history_file();
    // SQLite is read off the async runtime. The history is optional: a failed read or a stopped worker shows its
    // reason on a line, not an error page.
    let mut rows = match tokio::task::spawn_blocking(move || read_rows(&path, &teams)).await {
        Ok(Ok(rows)) => rows,
        Ok(Err(error)) => return unavailable(&url, read_reason(&error)),
        Err(error) => return unavailable(&url, &error.to_string()),
    };
    for row in &mut rows {
        row.item = item_of(state, &row.start);
    }
    render_at(&rows, machine_zone(), page_clock(), &url)
}

/// The reason shown on the line when the history cannot be read: what failed, without the path of the file or
/// SQLite's own text, because the page is read by remote callers.
pub(crate) fn read_reason(error: &ReadError) -> &'static str {
    match error {
        ReadError::Open { .. } => "the history file cannot be opened",
        ReadError::Empty { .. } => "the history file holds no run yet",
        ReadError::Newer { .. } => "the history file was written by a newer version",
        ReadError::Query { .. } => "a query of the history file failed",
        ReadError::Value { .. } => "a stored value of the history file is not valid",
        ReadError::TooLarge { .. } => "the history records exceed the read budget",
        ReadError::Cancelled => "the history read was cancelled",
    }
}

/// The item of the newest round of `start` while that round is open in its team of `state`.
fn item_of(state: &State, start: &RunStart) -> Option<String> {
    let round = start.rounds.last()?;
    let team = state.teams().iter().find(|team| team.id() == &start.team)?;
    let open = team.open_rounds().find(|open| open.id() == round)?;
    open.item().map(|item| item.to_string())
}

/// Reads the running runs of `teams` from the history at `path`, with the newest tool call of each.
pub(crate) fn read_rows(path: &Path, teams: &[TeamId]) -> Result<Vec<ActionRow>, ReadError> {
    // No selected teams means no rows to query; a missing history also means no runs. Opening SQLite creates
    // the `-wal` and `-shm` files, so an empty query must not open it.
    if teams.is_empty() || !path.exists() {
        return Ok(Vec::new());
    }
    let reader = Reader::open(path)?;
    let mut rows = Vec::new();
    for team in teams {
        for run in reader.running_runs_of_team(team)? {
            let last = reader.last_tool_call(&run.start.value.run)?;
            rows.push(ActionRow {
                last: last.as_ref().map(last_action),
                start: run.start.value,
                item: None,
            });
        }
    }
    Ok(rows)
}

/// The last action of a run from its newest tool call and the step after it: the outcome is the next step's error,
/// `no error` for another step, and `pending` when nothing followed.
fn last_action(found: &LastToolCall) -> LastAction {
    let result = match found.next.as_ref().map(|step| &step.value.event) {
        Some(ActivityEvent::Error(error)) => format!("error: {}", cut(error)),
        Some(ActivityEvent::Ended { result, .. }) if result.outcome == CallOutcome::Failed => {
            format!("error: {}", cut(result.failure.as_deref().unwrap_or("failed")))
        }
        Some(_) => "no error".to_owned(),
        None => "pending".to_owned(),
    };
    LastAction::new(found.call.value.at, tool_call_text(&found.call.value.event), result)
}

/// A tool call as what the row shows: a command cut, or any other call as `kind: what` with `what` cut.
/// The history gives only tool calls here; any other step is shown by its kind, so that a row never hides what it holds.
fn tool_call_text(event: &ActivityEvent) -> LastKind {
    match event {
        ActivityEvent::Command(text) => LastKind::Command(cut(text)),
        ActivityEvent::FileEdit { path } => LastKind::Other(format!("file edit: {}", cut(path))),
        ActivityEvent::BusCall { tool, arguments } => {
            LastKind::Other(format!("bus call: {}", cut(&format!("{tool} {arguments}"))))
        }
        ActivityEvent::ToolCall { name, summary } => {
            LastKind::Other(format!("tool call: {}", cut(&format!("{name} {summary}"))))
        }
        ActivityEvent::Text(_)
        | ActivityEvent::Error(_)
        | ActivityEvent::Info(_)
        | ActivityEvent::Ended { .. }
        | ActivityEvent::Control { .. } => LastKind::Other(StepKind::of(event).to_string()),
    }
}

/// `text` on one line, cut after [`MAX_TEXT_CHARS`] characters, with [`CUT_MARK`] when it was cut or had more lines.
fn cut(text: &str) -> String {
    let (first, more) = match text.split_once('\n') {
        Some((first, rest)) => (first, !rest.is_empty()),
        None => (text, false),
    };
    let first = first.strip_suffix('\r').unwrap_or(first);
    let mut shown: String = first.chars().take(MAX_TEXT_CHARS).collect();
    if more || first.chars().count() > MAX_TEXT_CHARS {
        shown.push_str(CUT_MARK);
    }
    shown
}

/// The section with its rows, newest first; `now` decides how the times are shown. The pages build it through
/// [`block`] and [`team_block`]; the unit tests call it directly.
#[cfg(test)]
pub(crate) fn render(rows: &[ActionRow], zone: Zone, now: Option<Timestamp>) -> Markup {
    render_at(rows, zone, now, &fragment_url(None))
}

/// The section with its rows, newest first, for a section that htmx refreshes from `url`.
fn render_at(rows: &[ActionRow], zone: Zone, now: Option<Timestamp>, url: &str) -> Markup {
    let mut ordered: Vec<&ActionRow> = rows.iter().collect();
    ordered.sort_by_key(|row| Reverse(row.time()));
    let mut html = open(url);
    for row in ordered {
        render_row(&mut html, row, zone, now);
    }
    html.raw("</ul></section>");
    html.finish()
}

/// The opening of the section and its list; a refresh from `url` replaces the whole section on `sse:tick`.
fn open(url: &str) -> Html {
    let mut html = Html::new();
    html.raw("<section id=\"current-actions\" hx-get=\"")
        .attr(url)
        .raw("\" hx-trigger=\"sse:tick\" hx-swap=\"outerHTML\"><h2>Current model actions</h2><ul>");
    html
}

/// The section when the history cannot be read: the list opened by [`open`] is closed before the line, and the line
/// carries the reason of the failure as text.
fn unavailable(url: &str, reason: &str) -> Markup {
    let mut html = open(url);
    html.raw("</ul><p>history unavailable</p><p data-reason>")
        .text(reason)
        .raw("</p></section>");
    html.finish()
}

/// A link whose text and address are escaped.
fn link(html: &mut Html, url: &str, text: &str) {
    html.raw("<a href=\"").attr(url).raw("\">").text(text).raw("</a>");
}

/// One row: team, round, item, agent, role, time and last action, and its result.
fn render_row(html: &mut Html, row: &ActionRow, zone: Zone, now: Option<Timestamp>) {
    let start = &row.start;
    let run = start.run.to_string();
    let task = start.task.to_string();
    html.raw("<li data-run=\"")
        .attr(&run)
        .raw("\" data-task=\"")
        .attr(&task)
        .raw("\">");
    let team = start.team.to_string();
    link(html, &format!("/team/{team}"), &team);
    if let Some(round) = start.rounds.last() {
        html.text(", ");
        let round = round.to_string();
        link(html, &format!("/round/{round}"), &round);
    }
    if let Some(item) = &row.item {
        html.text(&format!(", item {item}"));
    }
    html.text(", ");
    link(html, &format!("/model/{}", start.agent.name), &start.agent.name);
    html.text(", ").text(&start.role.to_string()).text(", ");
    let (at, result) = match &row.last {
        Some(last) => (last.at, Some(last.result.as_str())),
        None => (start.at, None),
    };
    link(html, &format!("/task/{task}#actions"), &shown(zone, at, now));
    html.text(" ").raw("<span data-last>");
    // A command's label stays outside the `<code>` and the command is escaped inside it, so that the text content
    // of the span is the action's plain text.
    match row.last.as_ref().map(|last| &last.kind) {
        Some(LastKind::Command(command)) => {
            html.text(COMMAND_LABEL)
                .raw("<code class=\"command\">")
                .text(command)
                .raw("</code>");
        }
        Some(LastKind::Other(text)) => {
            html.text(text);
        }
        None => {
            html.text(STARTING);
        }
    }
    html.raw("</span>");
    if let Some(result) = result {
        html.text(", ").raw("<span data-result>").text(result).raw("</span>");
    }
    html.raw("</li>");
}
