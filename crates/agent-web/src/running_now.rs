//! The "Running now" section on `/`, above the current teams: one row per running run of an open team, with its
//! agent and model, its task, and the whole command it runs now — never cut, unlike the rows of the model actions.

#[cfg(test)]
mod tests;

use std::path::Path;

use agent_core::cli::ActivityEvent;
use agent_core::history::{RunStart, StepKind};
use agent_core::ids::TeamId;
use agent_core::local_time::Zone;
use agent_core::state::{State, Timestamp};
use agent_runtime::history::{ReadError, Reader};
use agent_runtime::store::Home;

use crate::clock::{machine_zone, page_clock};
use crate::closed::is_closed;
use crate::current_actions::read_reason;
use crate::html::{Html, Markup};
use crate::when::shown;

/// The address htmx asks again on `sse:tick`.
const FRAGMENT_URL: &str = "/fragment/running-now";

/// What a run shows before its first tool call.
const STARTING: &str = "starting";

/// The line of a section with no running run.
const NOTHING_RUNS: &str = "No model is running.";

/// A running run, as the row shows it.
#[derive(Debug)]
pub(crate) struct RunningRow {
    /// The run's start: its agent and model, its task.
    pub(crate) start: RunStart,
    /// What it does now: its newest tool call; `None` before the first one.
    pub(crate) doing: Option<Doing>,
}

/// The newest tool call of a run, whole.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Doing {
    /// When the call was seen.
    pub(crate) at: Timestamp,
    /// What the call is.
    pub(crate) what: What,
}

/// A tool call by kind: the row writer decides its markup from this alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum What {
    /// A command the model runs, whole, every line of it; shown in `<code class="command">`.
    Command(String),
    /// Any other call — file edit, bus call, tool call — as `kind: what`, whole, in plain text.
    Other(String),
}

/// The section for `/` and its fragment. A missing or unreadable history shows a line instead of failing the page.
pub(crate) async fn block(home: &Home, state: &State) -> Markup {
    let teams: Vec<TeamId> = state
        .teams()
        .iter()
        .filter(|team| !is_closed(team))
        .map(|team| team.id().clone())
        .collect();
    let path = home.history_file();
    // SQLite is read off the async runtime; the history is optional, so a failure shows its reason on a line.
    match tokio::task::spawn_blocking(move || read_rows(&path, &teams)).await {
        Ok(Ok(rows)) => render(&rows, machine_zone(), page_clock()),
        Ok(Err(error)) => unavailable(read_reason(&error)),
        Err(error) => unavailable(&error.to_string()),
    }
}

/// Reads the running runs of `teams` from the history at `path`, each with its newest tool call, whole.
pub(crate) fn read_rows(path: &Path, teams: &[TeamId]) -> Result<Vec<RunningRow>, ReadError> {
    // RED stub: no row is read yet.
    if teams.is_empty() || !path.exists() || teams.len() < usize::MAX {
        return Ok(Vec::new());
    }
    let reader = Reader::open(path)?;
    let mut rows = Vec::new();
    for team in teams {
        for run in reader.running_runs_of_team(team)? {
            let doing = reader.last_tool_call(&run.start.value.run)?.map(|found| Doing {
                at: found.call.value.at,
                what: what_of(&found.call.value.event),
            });
            rows.push(RunningRow {
                start: run.start.value,
                doing,
            });
        }
    }
    Ok(rows)
}

/// A tool call as the row shows it, whole. The history gives only tool calls here; any other step is shown by its
/// kind, so that a row never hides what it holds.
fn what_of(event: &ActivityEvent) -> What {
    match event {
        ActivityEvent::Command(text) => What::Command(text.clone()),
        ActivityEvent::FileEdit { path } => What::Other(format!("file edit: {path}")),
        ActivityEvent::BusCall { tool, arguments } => What::Other(format!("bus call: {tool} {arguments}")),
        ActivityEvent::ToolCall { name, summary } => What::Other(format!("tool call: {name} {summary}")),
        ActivityEvent::Text(_) | ActivityEvent::Error(_) | ActivityEvent::Info(_) | ActivityEvent::Control { .. } => {
            What::Other(StepKind::of(event).to_string())
        }
    }
}

/// The section with its rows ordered by agent name, so that a row keeps its place between two refreshes; `now`
/// decides how the times are shown.
pub(crate) fn render(rows: &[RunningRow], zone: Zone, now: Option<Timestamp>) -> Markup {
    let mut ordered: Vec<&RunningRow> = rows.iter().collect();
    ordered.sort_by(|a, b| a.start.agent.name.cmp(&b.start.agent.name).then(a.start.run.cmp(&b.start.run)));
    let mut html = open();
    // RED stub: the rows are not written yet.
    if ordered.len() < usize::MAX {
        html.raw("</section>");
        return html.finish();
    }
    if ordered.is_empty() {
        html.raw("<p>").text(NOTHING_RUNS).raw("</p>");
    } else {
        html.raw("<ul>");
        for row in ordered {
            render_row(&mut html, row, zone, now);
        }
        html.raw("</ul>");
    }
    html.raw("</section>");
    html.finish()
}

/// The opening of the section; a refresh replaces the whole section on `sse:tick`.
fn open() -> Html {
    let mut html = Html::new();
    html.raw("<section id=\"running-now\" hx-get=\"")
        .attr(FRAGMENT_URL)
        .raw("\" hx-trigger=\"sse:tick\" hx-swap=\"outerHTML\"><h2>Running now</h2>");
    html
}

/// The section when the history cannot be read, with the reason as text.
fn unavailable(reason: &str) -> Markup {
    let mut html = open();
    html.raw("<p>history unavailable</p><p data-reason>")
        .text(reason)
        .raw("</p></section>");
    html.finish()
}

/// A link whose text and address are escaped.
fn link(html: &mut Html, url: &str, text: &str) {
    html.raw("<a href=\"").attr(url).raw("\">").text(text).raw("</a>");
}

/// The model of `start` as the row names it: the configured model, or the CLI with its default.
fn model_text(start: &RunStart) -> String {
    start.agent.model.as_ref().map_or_else(
        || format!("{}, default model", start.agent.cli),
        |model| model.as_str().to_owned(),
    )
}

/// One row: agent and model, task, the time of the newest call and the call itself, whole.
fn render_row(html: &mut Html, row: &RunningRow, zone: Zone, now: Option<Timestamp>) {
    let start = &row.start;
    let task = start.task.to_string();
    html.raw("<li data-run=\"")
        .attr(&start.run.to_string())
        .raw("\" data-task=\"")
        .attr(&task)
        .raw("\">");
    link(html, &format!("/model/{}", start.agent.name), &start.agent.name);
    html.text(" (")
        .raw("<span data-model>")
        .text(&model_text(start))
        .raw("</span>")
        .text("), ");
    link(html, &format!("/task/{task}"), &task);
    let at = row.doing.as_ref().map_or(start.at, |doing| doing.at);
    html.text(", ").text(&shown(zone, at, now)).text(": ");
    match row.doing.as_ref().map(|doing| &doing.what) {
        Some(What::Command(command)) => {
            html.raw("<code class=\"command\">").text(command).raw("</code>");
        }
        Some(What::Other(text)) => {
            html.raw("<span data-doing>").text(text).raw("</span>");
        }
        None => {
            html.raw("<span data-doing>").text(STARTING).raw("</span>");
        }
    }
    html.raw("</li>");
}
