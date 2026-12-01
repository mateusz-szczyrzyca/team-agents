//! The bus logs page `/bus-logs`: the bus messages of the teams that are not closed and the agentbus log records,
//! newest first. Read-only: both files are copied without the bus's lock, and a file that cannot be read is an error
//! line on the page, never a failed page.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use agent_core::local_time::Zone;
use agent_core::state::{State, Timestamp};
use agent_runtime::store::Home;
use serde_json::Value;

use crate::closed::is_closed;
use crate::html::{Html, Markup};
use crate::when;

/// Entries per page: the messages and the log records each get one page of this size.
pub(crate) const PAGE_SIZE: usize = 200;

/// The most bytes read from the end of one log file. Both files only grow and are never rotated, so a request reads
/// the newest part and no more; older entries are not reachable through the paging.
const MAX_TAIL_BYTES: u64 = 8 * 1024 * 1024;

/// What the page shows: the teams that are not closed with their members, the team filter, the zone of the times and
/// how many entries of each list the request needs.
#[derive(Debug, Clone)]
pub(crate) struct Scope {
    /// The teams that are not closed, each with the names of its members.
    teams: BTreeMap<String, BTreeSet<String>>,
    /// The team the page is filtered to; `None` shows every team.
    filter: Option<String>,
    /// The zone the times are shown in.
    zone: Zone,
    /// How many entries of each list are kept: the entries up to the requested page and one more, which tells whether
    /// a page after it exists.
    keep: usize,
}

impl Scope {
    /// The scope of page `page` (counted from one) of the teams of `state` that are not closed, filtered to `filter`.
    pub(crate) fn new(state: &State, filter: Option<&str>, zone: Zone, page: usize) -> Self {
        let teams = state
            .teams()
            .iter()
            .filter(|team| !is_closed(team))
            .map(|team| {
                let members = team
                    .crew()
                    .roster()
                    .into_iter()
                    .map(|(_, member)| member.agent().name().to_owned())
                    .collect();
                (team.id().as_str().to_owned(), members)
            })
            .collect();
        Self {
            teams,
            filter: filter.map(str::to_owned),
            zone,
            keep: page.saturating_mul(PAGE_SIZE).saturating_add(1),
        }
    }

    /// Whether an entry of `team` is shown: its team is not closed and is the filter, when one is given. An entry of no
    /// team is a record of the bus itself; it is shown only without a filter, and a message of no team is never shown.
    fn admits(&self, team: Option<&str>, no_team_shown: bool) -> bool {
        match team {
            Some(team) => self.teams.contains_key(team) && self.filter.as_deref().is_none_or(|wanted| wanted == team),
            None => no_team_shown && self.filter.is_none(),
        }
    }

    /// Whether `name` is a member of `team`, and so has a page at `/model/<name>`.
    fn is_member(&self, team: &str, name: &str) -> bool {
        self.teams.get(team).is_some_and(|members| members.contains(name))
    }
}

/// One bus message the page shows.
#[derive(Debug, Clone)]
pub(crate) struct Message {
    /// The message's ID, which the bus counts up: a larger ID is a newer message.
    id: u64,
    /// When the bus wrote the message.
    at: Timestamp,
    /// The sender: an agent's name, `agentbus` or a human's name.
    from: String,
    /// The recipient as the bus stores it.
    to: String,
    /// The team the message is bound to, which is not closed.
    team: String,
    /// The rendered text the agents read.
    text: String,
}

/// One agentbus log record the page shows.
#[derive(Debug, Clone)]
pub(crate) struct LogRecord {
    /// When the record was written.
    at: Timestamp,
    /// The record's level, as the log writes it (`info`, `warn`, ...).
    level: String,
    /// The stable event name of the record.
    event: String,
    /// The team the record is about; `None` for a record of no team.
    team: Option<String>,
}

/// What was read from the bus and the log: the entries the page may show, newest first, and one line per file that
/// could not be read or whose lines could not be decoded.
#[derive(Debug, Clone, Default)]
pub(crate) struct Logs {
    /// The messages of `bus/messages.jsonl` in scope, newest first, at most `Scope::keep`.
    messages: Vec<Message>,
    /// The records of `logs/agentbus.jsonl` in scope, newest first, at most `Scope::keep`.
    records: Vec<LogRecord>,
    /// What could not be read, one sentence each; it names no path.
    errors: Vec<String>,
}

/// Reads `bus/messages.jsonl` and `logs/agentbus.jsonl` of `home` from their ends, off the async workers, and keeps the
/// entries `scope` shows. A missing file is an empty log; any other failure is an error line, and the other file is
/// still read.
pub(crate) async fn load(home: &Home, scope: &Scope) -> Logs {
    let messages = home.root().join("bus").join("messages.jsonl");
    let records = home.root().join("logs").join("agentbus.jsonl");
    let scope = scope.clone();
    match tokio::task::spawn_blocking(move || read_logs(&messages, &records, &scope)).await {
        Ok(logs) => logs,
        Err(failure) => Logs {
            errors: vec![format!("the bus logs cannot be read ({failure})")],
            ..Logs::default()
        },
    }
}

/// The blocking part of [`load`].
fn read_logs(messages: &Path, records: &Path, scope: &Scope) -> Logs {
    let mut logs = Logs::default();
    match read_tail(messages) {
        Ok(bytes) => {
            let (mut found, undecoded) = scan(
                &bytes,
                scope.keep,
                |value| message(value, scope),
                |found: &Message| scope.admits(Some(&found.team), false),
            );
            // The file is in the order of the IDs; sorting keeps the order even if a line was written out of turn.
            found.sort_by_key(|found| std::cmp::Reverse(found.id));
            logs.messages = found;
            if undecoded > 0 {
                logs.errors
                    .push(format!("{undecoded} line(s) of the bus messages cannot be decoded"));
            }
        }
        Err(kind) => logs.errors.push(format!("the bus messages cannot be read ({kind})")),
    }
    match read_tail(records) {
        Ok(bytes) => {
            let (found, undecoded) = scan(
                &bytes,
                scope.keep,
                |value| log_record(value, scope),
                |found: &LogRecord| scope.admits(found.team.as_deref(), true),
            );
            logs.records = found;
            if undecoded > 0 {
                logs.errors
                    .push(format!("{undecoded} line(s) of the agentbus log cannot be decoded"));
            }
        }
        Err(kind) => logs.errors.push(format!("the agentbus log cannot be read ({kind})")),
    }
    logs
}

/// The last [`MAX_TAIL_BYTES`] of the file at `path`, starting at a line start; empty when the file does not exist.
/// Any other failure is its kind.
fn read_tail(path: &Path) -> Result<Vec<u8>, std::io::ErrorKind> {
    let mut file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(source) => return Err(source.kind()),
    };
    let length = file.metadata().map_err(|source| source.kind())?.len();
    let start = length.saturating_sub(MAX_TAIL_BYTES);
    file.seek(SeekFrom::Start(start)).map_err(|source| source.kind())?;
    let mut bytes = Vec::new();
    file.take(MAX_TAIL_BYTES)
        .read_to_end(&mut bytes)
        .map_err(|source| source.kind())?;
    if start > 0 {
        // The read began inside a line: drop that first, partial line.
        match bytes.iter().position(|byte| *byte == b'\n') {
            Some(end) => {
                bytes.drain(..=end);
            }
            None => bytes.clear(),
        }
    }
    Ok(bytes)
}

/// Decodes the lines of `bytes` from the last to the first with `decode_one` and keeps those `admitted` accepts, until
/// `keep` are kept. Returns them newest first and the number of lines read that could not be decoded.
fn scan<T>(
    bytes: &[u8],
    keep: usize,
    decode_one: impl Fn(&Value) -> Option<T>,
    admitted: impl Fn(&T) -> bool,
) -> (Vec<T>, usize) {
    let mut found = Vec::new();
    let mut undecoded = 0;
    for line in bytes.rsplit(|byte| *byte == b'\n').filter(|line| !line.is_empty()) {
        if found.len() >= keep {
            break;
        }
        // A line that is not JSON, or lacks a field the entry needs, is counted and shown as an error line.
        let item = match serde_json::from_slice::<Value>(line) {
            Ok(value) => decode_one(&value),
            Err(_) => None,
        };
        match item {
            Some(item) if admitted(&item) => found.push(item),
            Some(_) => {}
            None => undecoded += 1,
        }
    }
    (found, undecoded)
}

/// The string under `key` of a JSON object, or `None` when it is missing or not a string.
fn string_of(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_owned)
}

/// The time under `key`: the bus writes `YYYY-MM-DD HH:MM:SS` in the machine's zone, the log RFC 3339 in UTC; both are
/// read in `zone`.
fn time_of(value: &Value, key: &str, zone: Zone) -> Option<Timestamp> {
    zone.parse_typed(value.get(key)?.as_str()?).ok()
}

/// One message of the bus file: a JSON object with its `id`, `ts`, `from`, `to` and `text`. Its team is the `team`
/// field, or the `to` of a message bound to `team:<id>` (the bus leaves `team` empty there); a message of no team gets
/// the empty team, which no scope admits.
fn message(value: &Value, scope: &Scope) -> Option<Message> {
    let to = string_of(value, "to")?;
    let team = string_of(value, "team")
        .or_else(|| to.strip_prefix("team:").map(str::to_owned))
        .unwrap_or_default();
    Some(Message {
        id: value.get("id").and_then(Value::as_u64)?,
        at: time_of(value, "ts", scope.zone)?,
        from: string_of(value, "from")?,
        to,
        team,
        text: string_of(value, "text")?,
    })
}

/// One record of the agentbus log: a JSON object with `ts`, `level` and `event`; its team is the `team` field.
fn log_record(value: &Value, scope: &Scope) -> Option<LogRecord> {
    Some(LogRecord {
        at: time_of(value, "ts", scope.zone)?,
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

/// The entries on page `page` (counted from one) of `items`, and whether a page after it has entries.
fn page_of<T>(items: &[T], page: usize) -> (Vec<&T>, bool) {
    let start = page.saturating_sub(1).saturating_mul(PAGE_SIZE);
    let shown = items.iter().skip(start).take(PAGE_SIZE).collect();
    (shown, items.len() > start.saturating_add(PAGE_SIZE))
}

/// The bus logs page: the error line, the filter, the messages and the records of the page, and the links to the
/// pages before and after it. `page` is counted from one; `now` is the moment the page is built.
pub(crate) fn page_markup(scope: &Scope, logs: &Logs, page: usize, now: Option<Timestamp>) -> Markup {
    let (messages_page, more_messages) = page_of(&logs.messages, page);
    let (records_page, more_records) = page_of(&logs.records, page);
    let mut html = Html::new();
    html.raw("<h1>").text("Bus logs").raw("</h1>");
    html.raw("<form method=\"get\" action=\"/bus-logs\"><label>Team <input name=\"team\" value=\"")
        .attr(scope.filter.as_deref().unwrap_or_default())
        .raw("\"></label> <button>Filter</button></form>");
    if !logs.errors.is_empty() {
        html.raw("<p id=\"bus-error\" class=\"error\">")
            .text(&logs.errors.join(" · "))
            .raw("</p>");
    }
    html.raw("<section id=\"bus-messages\">");
    for message in messages_page {
        render_message(&mut html, scope, message, now);
    }
    html.raw("</section><section id=\"bus-log\">");
    for record in records_page {
        render_record(&mut html, scope, record, now);
    }
    html.raw("</section>");
    paging(&mut html, scope.filter.as_deref(), page, more_messages || more_records);
    html.finish()
}

/// One message: its ID and team in `data-*` attributes, its time, sender, recipient and team, then its text.
fn render_message(html: &mut Html, scope: &Scope, message: &Message, now: Option<Timestamp>) {
    html.raw("<article class=\"bus-message\" data-id=\"")
        .text(&message.id.to_string())
        .raw("\" data-team=\"")
        .attr(&message.team)
        .raw("\"><p>")
        .text(&when::shown(scope.zone, message.at, now))
        .raw(" · ");
    endpoint(html, scope, &message.team, &message.from);
    html.raw(" → ");
    endpoint(html, scope, &message.team, &message.to);
    html.raw(" · ");
    team_link(html, &message.team);
    html.raw("</p><pre>").text(&message.text).raw("</pre></article>");
}

/// One log record: its level in a `data-level` attribute, its time, level, event and team.
fn render_record(html: &mut Html, scope: &Scope, record: &LogRecord, now: Option<Timestamp>) {
    html.raw("<p class=\"bus-record\" data-level=\"")
        .attr(&record.level)
        .raw("\" data-team=\"")
        .attr(record.team.as_deref().unwrap_or_default())
        .raw("\">")
        .text(&when::shown(scope.zone, record.at, now))
        .raw(" · ")
        .text(&record.level)
        .raw(" · ")
        .text(&record.event);
    if let Some(team) = &record.team {
        html.raw(" · ");
        team_link(html, team);
    }
    html.raw("</p>");
}

/// The link to the page of `team`.
fn team_link(html: &mut Html, team: &str) {
    html.raw("<a href=\"/team/")
        .attr(team)
        .raw("\">")
        .text(team)
        .raw("</a>");
}

/// A sender or recipient: a member of `team` links to its model page; any other name (the bus itself, a human, the
/// team as a recipient) is plain text, since it has no page.
fn endpoint(html: &mut Html, scope: &Scope, team: &str, name: &str) {
    if scope.is_member(team, name) {
        html.raw("<a href=\"/model/")
            .attr(name)
            .raw("\">")
            .text(name)
            .raw("</a>");
    } else {
        html.text(name);
    }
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
