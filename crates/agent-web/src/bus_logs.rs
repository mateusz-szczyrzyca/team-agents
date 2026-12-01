//! The bus logs page `/bus-logs`: the bus messages of the teams that are not closed and the agentbus log records,
//! newest first. Read-only: both files are copied without the bus's lock, and a file that cannot be read is an error
//! line on the page, never a failed page.

use std::cmp::Reverse;
use std::collections::BTreeSet;
use std::path::Path;

use agent_core::state::State;
use agent_runtime::store::Home;
use serde_json::Value;

use crate::closed::is_closed;
use crate::html::{Html, Markup};

/// Entries per page: the messages and the log records each get one page of this size.
pub(crate) const PAGE_SIZE: usize = 200;

/// One bus message the page may show.
#[derive(Debug, Clone)]
pub(crate) struct Message {
    /// The message's ID, which the bus counts up: a larger ID is a newer message.
    id: u64,
    /// The local time the bus wrote, as it is stored.
    ts: String,
    /// The sender: an agent's name, `agentbus` or a human's name.
    from: String,
    /// The recipient as the bus stores it.
    to: String,
    /// The team the message is bound to; `None` for a message of no team.
    team: Option<String>,
    /// The rendered text the agents read.
    text: String,
}

/// One agentbus log record the page may show.
#[derive(Debug, Clone)]
pub(crate) struct LogRecord {
    /// The UTC time of the record, as the log writes it.
    ts: String,
    /// The record's level, as the log writes it (`info`, `warn`, ...).
    level: String,
    /// The stable event name of the record.
    event: String,
    /// The team the record is about; `None` for a record of no team.
    team: Option<String>,
}

/// What was read from the bus and the log: the messages and the records in file order, and one line per file that
/// could not be read or whose lines could not be decoded.
#[derive(Debug, Clone, Default)]
pub(crate) struct Logs {
    /// The messages of `bus/messages.jsonl` that could be decoded, oldest first.
    messages: Vec<Message>,
    /// The records of `logs/agentbus.jsonl` that could be decoded, oldest first.
    records: Vec<LogRecord>,
    /// What could not be read, one sentence each; it names no path.
    errors: Vec<String>,
}

/// Reads `bus/messages.jsonl` and `logs/agentbus.jsonl` of `home`. A missing file is an empty log; any other failure
/// is an error line, and the other file is still read.
pub(crate) async fn load(home: &Home) -> Logs {
    let mut logs = Logs::default();
    let messages = home.root().join("bus").join("messages.jsonl");
    match read_lines(&messages).await {
        Ok(lines) => {
            let (decoded, undecoded) = decode(&lines, message);
            logs.messages = decoded;
            if undecoded > 0 {
                logs.errors
                    .push(format!("{undecoded} line(s) of the bus messages cannot be decoded"));
            }
        }
        Err(kind) => logs.errors.push(format!("the bus messages cannot be read ({kind:?})")),
    }
    let records = home.root().join("logs").join("agentbus.jsonl");
    match read_lines(&records).await {
        Ok(lines) => {
            let (decoded, undecoded) = decode(&lines, log_record);
            logs.records = decoded;
            if undecoded > 0 {
                logs.errors
                    .push(format!("{undecoded} line(s) of the agentbus log cannot be decoded"));
            }
        }
        Err(kind) => logs.errors.push(format!("the agentbus log cannot be read ({kind:?})")),
    }
    logs
}

/// The lines of the file at `path`, or an empty list when the file does not exist. Any other failure is its kind.
async fn read_lines(path: &Path) -> Result<Vec<Vec<u8>>, std::io::ErrorKind> {
    match tokio::fs::read(path).await {
        Ok(bytes) => Ok(bytes
            .split(|byte| *byte == b'\n')
            .filter(|line| !line.is_empty())
            .map(<[u8]>::to_vec)
            .collect()),
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(source) => Err(source.kind()),
    }
}

/// Decodes each line with `decode_one`; returns the decoded ones in order and the number of lines that failed.
fn decode<T>(lines: &[Vec<u8>], decode_one: fn(&Value) -> Option<T>) -> (Vec<T>, usize) {
    let mut decoded = Vec::new();
    let mut undecoded = 0;
    for line in lines {
        // A line that is not JSON, or lacks a field the entry needs, is counted and shown as an error line.
        let item = match serde_json::from_slice::<Value>(line) {
            Ok(value) => decode_one(&value),
            Err(_) => None,
        };
        match item {
            Some(item) => decoded.push(item),
            None => undecoded += 1,
        }
    }
    (decoded, undecoded)
}

/// The string under `key` of a JSON object, or `None` when it is missing or not a string.
fn string_of(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_owned)
}

/// One message of the bus file: a JSON object with its `id`, `ts`, `from`, `to` and `text`. Its team is the `team`
/// field, or the `to` of a message bound to `team:<id>`.
fn message(value: &Value) -> Option<Message> {
    let id = value.get("id").and_then(Value::as_u64)?;
    let to = string_of(value, "to")?;
    let team = string_of(value, "team").or_else(|| to.strip_prefix("team:").map(str::to_owned));
    Some(Message {
        id,
        ts: string_of(value, "ts")?,
        from: string_of(value, "from")?,
        to,
        team,
        text: string_of(value, "text")?,
    })
}

/// One record of the agentbus log: a JSON object with `ts`, `level` and `event`; its team is the `team` field.
fn log_record(value: &Value) -> Option<LogRecord> {
    Some(LogRecord {
        ts: string_of(value, "ts")?,
        level: string_of(value, "level")?,
        event: string_of(value, "event")?,
        team: string_of(value, "team"),
    })
}

/// The team filter of the query string `team=<id>`; `None` when it is missing or empty.
pub(crate) fn team_filter(query: Option<&str>) -> Option<&str> {
    query
        .unwrap_or_default()
        .split('&')
        .find_map(|pair| pair.strip_prefix("team="))
        .filter(|team| !team.is_empty())
}

/// The messages and records the page shows, newest first. A message is shown when it is bound to a team that is not
/// closed and that is `filter`, when one is given; a message of no team is not a team's message and is never shown.
/// A record is shown when its team is not closed and is `filter`, when one is given; a record of no team is shown only
/// without a filter.
pub(crate) fn visible<'a>(
    logs: &'a Logs,
    state: &State,
    filter: Option<&str>,
) -> (Vec<&'a Message>, Vec<&'a LogRecord>) {
    let open: BTreeSet<&str> = state
        .teams()
        .iter()
        .filter(|team| !is_closed(team))
        .map(|team| team.id().as_str())
        .collect();
    let in_scope = |team: &str| open.contains(team) && filter.is_none_or(|wanted| wanted == team);
    let mut messages: Vec<&Message> = logs
        .messages
        .iter()
        .filter(|message| message.team.as_deref().is_some_and(in_scope))
        .collect();
    messages.sort_by_key(|message| Reverse(message.id));
    let records: Vec<&LogRecord> = logs
        .records
        .iter()
        .rev()
        .filter(|record| match record.team.as_deref() {
            Some(team) => in_scope(team),
            None => filter.is_none(),
        })
        .collect();
    (messages, records)
}

/// The entries on page `page` (counted from one) of `items`, and whether a page after it has entries.
fn page_of<T>(items: &[T], page: usize) -> (Vec<&T>, bool) {
    let start = page.saturating_sub(1).saturating_mul(PAGE_SIZE);
    let shown = items.iter().skip(start).take(PAGE_SIZE).collect();
    (shown, items.len() > start.saturating_add(PAGE_SIZE))
}

/// The bus logs page: the error line, the filter, the messages and the records of the page, and the links to the
/// pages before and after it. `page` is counted from one.
pub(crate) fn page_markup(state: &State, logs: &Logs, filter: Option<&str>, page: usize) -> Markup {
    let (messages, records) = visible(logs, state, filter);
    let (messages_page, more_messages) = page_of(&messages, page);
    let (records_page, more_records) = page_of(&records, page);
    let mut html = Html::new();
    html.raw("<h1>").text("Bus logs").raw("</h1>");
    html.raw("<form method=\"get\" action=\"/bus-logs\"><label>Team <input name=\"team\" value=\"")
        .attr(filter.unwrap_or_default())
        .raw("\"></label> <button>Filter</button></form>");
    if !logs.errors.is_empty() {
        html.raw("<p id=\"bus-error\" class=\"error\">")
            .text(&logs.errors.join(" · "))
            .raw("</p>");
    }
    html.raw("<section id=\"bus-messages\">");
    for message in messages_page {
        html.raw("<article class=\"bus-message\" data-id=\"")
            .text(&message.id.to_string())
            .raw("\" data-team=\"")
            .attr(message.team.as_deref().unwrap_or_default())
            .raw("\"><p>")
            .text(&message.ts)
            .raw(" · ")
            .text(&message.from)
            .raw(" → ")
            .text(&message.to)
            .raw("</p><pre>")
            .text(&message.text)
            .raw("</pre></article>");
    }
    html.raw("</section><section id=\"bus-log\">");
    for record in records_page {
        html.raw("<p class=\"bus-record\" data-level=\"")
            .attr(&record.level)
            .raw("\">")
            .text(&record.ts)
            .raw(" · ")
            .text(&record.level)
            .raw(" · ")
            .text(&record.event)
            .raw(" · ")
            .text(record.team.as_deref().unwrap_or_default())
            .raw("</p>");
    }
    html.raw("</section>");
    paging(&mut html, filter, page, more_messages || more_records);
    html.finish()
}

/// The links to the page before and to the page after, the team filter kept in each.
fn paging(html: &mut Html, filter: Option<&str>, page: usize, more: bool) {
    html.raw("<nav id=\"bus-paging\">");
    if page > 1 {
        link(html, filter, page - 1, "Newer");
    }
    if more {
        link(html, filter, page + 1, "Older");
    }
    html.raw("</nav>");
}

/// One link to `page` of the bus logs, with `filter` kept when it is given.
fn link(html: &mut Html, filter: Option<&str>, page: usize, label: &'static str) {
    let team = filter.map(|team| format!("&team={team}")).unwrap_or_default();
    html.raw("<a href=\"")
        .attr(&format!("/bus-logs?page={page}{team}"))
        .raw("\">")
        .raw(label)
        .raw("</a> ");
}
