//! The daemon logs page `/demon-logs` and its fragment: the records of the daemon's own log in `history.db`, newest
//! first, cut into pages by the history reader in SQL. Read-only: the history is opened for reading and a page never
//! reads more rows than it shows.

use std::path::Path;

use agent_core::local_time::Zone;
use agent_core::log::LogEntry;
use agent_core::state::Timestamp;
use agent_runtime::history::{LogPageQuery, MinLevel, ReadError, Reader};
use agent_runtime::store::Home;

use crate::html::{Html, Markup};
use crate::when;

/// Rows of one page: the limit of every read of the log.
pub(crate) const PAGE_SIZE: u32 = 200;

/// The most characters of the filter text that are used; a longer text is cut, so that a request cannot make the
/// database match against an unbounded pattern.
const MAX_TEXT_CHARS: usize = 200;

/// The levels the filter offers, in the order of the form: the query value, the least severe level it shows and the
/// text of the option.
const LEVELS: [(&str, MinLevel, &str); 3] = [
    ("warn", MinLevel::Warn, "Warnings and errors"),
    ("info", MinLevel::Info, "Information and above"),
    ("all", MinLevel::All, "Everything"),
];

/// What a request of the page asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Request {
    /// The least severe level shown.
    level: MinLevel,
    /// The text a row must contain; `None` shows every row.
    text: Option<String>,
    /// Only rows with a smaller ID are shown: the page after the one whose smallest ID this is. `None` is the newest
    /// page, which refreshes by itself.
    before: Option<i64>,
}

impl Request {
    /// The request of the query string `query`: `level=warn|info|all` (anything else is `info`), `q=<text>` and
    /// `before=<id>`. A missing or malformed value is the default one, never an error.
    pub(crate) fn parse(query: Option<&str>) -> Self {
        let mut request = Self {
            level: MinLevel::Info,
            text: None,
            before: None,
        };
        for pair in query.unwrap_or_default().split('&') {
            let Some((key, value)) = pair.split_once('=') else {
                continue;
            };
            match key {
                "level" => {
                    if let Some((_, level, _)) = LEVELS.iter().find(|(name, _, _)| *name == value) {
                        request.level = *level;
                    }
                }
                "q" => {
                    let text: String = percent_decode(value).chars().take(MAX_TEXT_CHARS).collect();
                    request.text = (!text.is_empty()).then_some(text);
                }
                "before" => request.before = value.parse::<i64>().ok().filter(|id| *id > 0),
                _ => {}
            }
        }
        request
    }

    /// The query of the history reader for this request.
    fn to_query(&self) -> LogPageQuery {
        LogPageQuery {
            before: self.before,
            min_level: self.level,
            text: self.text.clone(),
            limit: PAGE_SIZE,
        }
    }

    /// The query string that asks for this request's filter, with `before` when the link is to an older page.
    fn query_string(&self, before: Option<i64>) -> String {
        let name = LEVELS
            .iter()
            .find(|(_, level, _)| *level == self.level)
            .map_or("info", |(name, _, _)| name);
        let mut query = format!("level={name}");
        if let Some(text) = &self.text {
            query.push_str("&q=");
            query.push_str(&percent_encode(text));
        }
        if let Some(before) = before {
            query = format!("{query}&before={before}");
        }
        query
    }
}

/// Why the daemon log cannot be shown.
#[derive(Debug, thiserror::Error)]
pub(crate) enum LogsError {
    /// The history cannot be read; the reader's error names the file, so the page does not repeat it.
    #[error("cannot read the daemon log")]
    Read(#[source] ReadError),
    /// The task that reads the history ended without a result.
    #[error("the daemon log was not read")]
    Task(#[source] tokio::task::JoinError),
}

/// The page of the daemon log that `request` asks for, newest first, read off the async workers.
///
/// # Errors
/// [`LogsError::Read`] when the history file exists but cannot be read, [`LogsError::Task`] when the reading task
/// failed.
pub(crate) async fn load(home: &Home, request: &Request) -> Result<Vec<LogEntry>, LogsError> {
    let history = home.history_file();
    let query = request.to_query();
    match tokio::task::spawn_blocking(move || read(&history, &query)).await {
        Ok(read) => read.map_err(LogsError::Read),
        Err(source) => Err(LogsError::Task(source)),
    }
}

/// The blocking part of [`load`].
fn read(history: &Path, query: &LogPageQuery) -> Result<Vec<LogEntry>, ReadError> {
    // The history is only read, so a file that is not there is the specified start of a home, not a race to handle.
    if !history.is_file() {
        return Ok(Vec::new());
    }
    match Reader::open(history) {
        Ok(reader) => reader.daemon_logs_page(query),
        // A history no daemon has written to yet has no log.
        Err(ReadError::Empty { .. }) => Ok(Vec::new()),
        Err(source) => Err(source),
    }
}

/// The whole page: the title, the filter form and the rows.
pub(crate) fn page_markup(request: &Request, entries: &[LogEntry], zone: Zone, now: Option<Timestamp>) -> Markup {
    let mut html = Html::new();
    html.raw("<h1>").text("Daemon logs").raw("</h1>");
    html.raw("<form id=\"log-filter\" method=\"get\" action=\"/demon-logs\"><label>")
        .text("Level ")
        .raw("<select name=\"level\">");
    for (name, level, label) in LEVELS {
        html.raw("<option value=\"").attr(name).raw("\"");
        if level == request.level {
            html.raw(" selected");
        }
        html.raw(">").text(label).raw("</option>");
    }
    html.raw("</select></label> <label>")
        .text("Text ")
        .raw("<input name=\"q\" type=\"search\" value=\"")
        .attr(request.text.as_deref().unwrap_or_default())
        .raw("\"></label> <button type=\"submit\">")
        .text("Filter")
        .raw("</button></form>");
    html.trusted(&rows_markup(request, entries, zone, now));
    html.finish()
}

/// The rows and the link to the older ones: the part of the page that refreshes. The newest page asks for itself
/// again on every `tick`; a page of older rows does not change and is static.
pub(crate) fn rows_markup(request: &Request, entries: &[LogEntry], zone: Zone, now: Option<Timestamp>) -> Markup {
    let mut html = Html::new();
    html.raw("<section id=\"log-rows\"");
    if request.before.is_none() {
        html.raw(" hx-get=\"/fragment/demon-logs?")
            .attr(&request.query_string(None))
            .raw("\" hx-trigger=\"sse:tick\" hx-swap=\"outerHTML\"");
    }
    html.raw(">");
    if entries.is_empty() {
        html.raw("<p>").text("No log records.").raw("</p></section>");
        return html.finish();
    }
    html.raw("<table><thead><tr>");
    for heading in ["Time", "Level", "Module", "Event", "Team", "Task", "Message"] {
        html.raw("<th>").text(heading).raw("</th>");
    }
    html.raw("</tr></thead><tbody>");
    for entry in entries {
        row(&mut html, entry, zone, now);
    }
    html.raw("</tbody></table>");
    if let Some(last) = entries
        .last()
        .filter(|_| u32::try_from(entries.len()).is_ok_and(|shown| shown >= PAGE_SIZE))
    {
        html.raw("<p><a href=\"/demon-logs?")
            .attr(&request.query_string(Some(last.id())))
            .raw("\">")
            .text("Older")
            .raw("</a></p>");
    }
    html.raw("</section>");
    html.finish()
}

/// One row of the table.
fn row(html: &mut Html, entry: &LogEntry, zone: Zone, now: Option<Timestamp>) {
    let level = entry.level().to_string();
    html.raw("<tr data-id=\"")
        .attr(&entry.id().to_string())
        .raw("\" data-level=\"")
        .attr(&level)
        .raw("\"><td data-label=\"Time\">")
        .text(&when::shown(zone, entry.at(), now))
        .raw("</td><td data-label=\"Level\">")
        .text(&level)
        .raw("</td><td data-label=\"Module\">")
        .text(entry.module())
        .raw("</td><td data-label=\"Event\">")
        .text(&entry.event().to_string())
        .raw("</td><td data-label=\"Team\">");
    if let Some(team) = entry.team() {
        html.raw("<a href=\"/team/")
            .attr(team.as_str())
            .raw("\">")
            .text(team.as_str())
            .raw("</a>");
    }
    html.raw("</td><td data-label=\"Task\">");
    if let Some(task) = entry.task() {
        html.raw("<a href=\"/task/")
            .attr(task.as_str())
            .raw("\">")
            .text(task.as_str())
            .raw("</a>");
    }
    html.raw("</td><td data-label=\"Message\">").text(entry.message());
    if entry.count().get() > 1 {
        html.raw(" <span class=\"log-count\">")
            .text(&format!("×{}", entry.count()))
            .raw("</span>");
    }
    html.raw("</td></tr>");
}

/// The text of a query value: `+` is a space and `%XX` is the byte it names. A `%` that is not followed by two
/// hexadecimal digits stands for itself, and bytes that are not UTF-8 become the replacement character: a filter
/// typed into a URL by hand is never an error.
fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while let Some(&byte) = bytes.get(at) {
        let escaped = (byte == b'%')
            .then(|| bytes.get(at + 1..at + 3))
            .flatten()
            .and_then(|digits| std::str::from_utf8(digits).ok())
            .and_then(|digits| u8::from_str_radix(digits, 16).ok());
        match (byte, escaped) {
            (_, Some(value)) => {
                decoded.push(value);
                at += 3;
            }
            (b'+', None) => {
                decoded.push(b' ');
                at += 1;
            }
            (other, None) => {
                decoded.push(other);
                at += 1;
            }
        }
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

/// `value` as a query value: every byte but the unreserved characters of RFC 3986 becomes `%XX`.
fn percent_encode(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.extend(format!("%{byte:02X}").chars());
        }
    }
    encoded
}

#[cfg(test)]
mod tests;
