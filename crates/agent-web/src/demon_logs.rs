//! The daemon logs page `/demon-logs` and its fragment: the rows of the daemon log, newest first, filtered by level and
//! text and paged by a cursor. Read-only: the rows come from `Reader::daemon_logs_page`, a page of at most
//! [`PAGE_SIZE`] rows, and a history that cannot be read is an error line, never a failed server.

use std::num::ParseIntError;
use std::path::Path;

use agent_core::local_time::Zone;
use agent_core::log::LogEntry;
use agent_core::state::Timestamp;
use agent_runtime::history::{LogPageQuery, MinLevel, ReadError, Reader};
use agent_runtime::store::Home;

use crate::current_actions::read_reason;
use crate::html::{Html, Markup};
use crate::when::shown;

/// Rows per page: the newest page and each page reached by `Older` hold this many rows at most.
pub(crate) const PAGE_SIZE: u32 = 200;

/// What a request asks for: the lowest level shown, the text searched and the cursor of an older page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Filter {
    /// The lowest level shown; the page starts at `info`.
    level: MinLevel,
    /// The text searched in the rows; `None` searches nothing.
    text: Option<String>,
    /// Only the rows whose ID is below this one; `None` is the newest page.
    before: Option<i64>,
}

/// A query string that is not a filter of this page.
#[derive(Debug, thiserror::Error)]
pub(crate) enum FilterError {
    /// The `level=` value is not `warn`, `info` or `all`.
    #[error("the level of the page must be warn, info or all")]
    Level,
    /// A value is not valid UTF-8 once its escapes are decoded.
    #[error("a value of the page is not valid UTF-8")]
    Text {
        /// Where the decoded bytes stop being UTF-8.
        #[source]
        source: std::string::FromUtf8Error,
    },
    /// The `before=` cursor is not a row ID.
    #[error("the cursor before= of the page is not a row ID")]
    Cursor {
        /// Why the value is not a number.
        #[source]
        source: ParseIntError,
    },
}

/// Why the rows of a page cannot be shown.
#[derive(Debug, thiserror::Error)]
pub(crate) enum LoadError {
    /// The history file cannot be read; the reader's error gives the reason.
    #[error("the history cannot be read")]
    Read {
        /// What the reader found.
        #[source]
        source: ReadError,
    },
    /// The task that reads the history stopped before it answered.
    #[error("the history reader stopped")]
    Task {
        /// Why the task stopped.
        #[source]
        source: tokio::task::JoinError,
    },
}

impl LoadError {
    /// The reason shown on the page: what failed, without the path of the file or the text of the database.
    pub(crate) fn reason(&self) -> &'static str {
        match self {
            Self::Read { source } => read_reason(source),
            Self::Task { .. } => "the history reader stopped before it answered",
        }
    }
}

impl Filter {
    /// The filter of the query string `query`: `level=warn|info|all` (default `info`), `q=<text>` (default none) and
    /// `before=<id>` (default: the newest page). A value that is repeated takes its last occurrence.
    ///
    /// # Errors
    /// [`FilterError`] when the level is unknown, the text is not UTF-8 or the cursor is not a number.
    pub(crate) fn parse(query: Option<&str>) -> Result<Self, FilterError> {
        let mut filter = Self {
            level: MinLevel::Info,
            text: None,
            before: None,
        };
        for pair in query.unwrap_or_default().split('&') {
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            match name {
                "level" => {
                    filter.level = match decode(value)?.as_str() {
                        "" | "info" => MinLevel::Info,
                        "warn" => MinLevel::Warn,
                        "all" => MinLevel::All,
                        _ => return Err(FilterError::Level),
                    };
                }
                "q" => {
                    let text = decode(value)?;
                    filter.text = (!text.is_empty()).then_some(text);
                }
                "before" => {
                    let before = value.parse::<i64>().map_err(|source| FilterError::Cursor { source })?;
                    filter.before = Some(before);
                }
                _ => {}
            }
        }
        Ok(filter)
    }

    /// The query string of this filter without the cursor: `level=…&q=…`, with the text escaped.
    fn query_string(&self) -> String {
        let mut query = format!("level={}", level_name(self.level));
        if let Some(text) = &self.text {
            query.push_str("&q=");
            query.push_str(&encode(text));
        }
        query
    }
}

/// The rows of the page of `home` that `filter` asks for, newest first. A history that does not exist has no rows.
///
/// # Errors
/// [`LoadError`] when the history file cannot be read or the reading task stops.
pub(crate) async fn load(home: &Home, filter: &Filter) -> Result<Vec<LogEntry>, LoadError> {
    let path = home.history_file();
    let query = LogPageQuery {
        before: filter.before,
        min_level: filter.level,
        text: filter.text.clone(),
        limit: PAGE_SIZE,
    };
    match tokio::task::spawn_blocking(move || read_page(&path, &query)).await {
        Ok(rows) => rows,
        Err(source) => Err(LoadError::Task { source }),
    }
}

/// The blocking part of [`load`]: opens the history of `path` and reads the page of `query`.
fn read_page(path: &Path, query: &LogPageQuery) -> Result<Vec<LogEntry>, LoadError> {
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let reader = match Reader::open(path) {
        Ok(reader) => reader,
        // A history no daemon has written to yet has no rows.
        Err(ReadError::Empty { .. }) => return Ok(Vec::new()),
        Err(source) => return Err(LoadError::Read { source }),
    };
    reader
        .daemon_logs_page(query)
        .map_err(|source| LoadError::Read { source })
}

/// The whole page: the filter form, then the section of the rows, which refreshes on ticks only while it is the newest
/// page. `now` decides how the times are shown.
pub(crate) fn page_markup(filter: &Filter, rows: &[LogEntry], zone: Zone, now: Option<Timestamp>) -> Markup {
    let mut html = Html::new();
    html.raw("<h2>Daemon logs</h2><form id=\"log-filter\" method=\"get\" action=\"/demon-logs\">")
        .raw("<label>Level <select name=\"level\">");
    for (value, level) in [
        ("warn", MinLevel::Warn),
        ("info", MinLevel::Info),
        ("all", MinLevel::All),
    ] {
        html.raw("<option value=\"")
            .raw(value)
            .raw("\"")
            .raw(if level == filter.level { " selected" } else { "" })
            .raw(">")
            .raw(value)
            .raw("</option>");
    }
    html.raw("</select></label> <label>Text <input type=\"search\" name=\"q\" value=\"");
    html.attr(filter.text.as_deref().unwrap_or_default());
    html.raw("\"></label> <button type=\"submit\">Filter</button></form>");
    html.trusted(&section(filter, rows, zone, now));
    html.finish()
}

/// The section of the rows: a table, and an `Older` link when the page is full. The newest page is refreshed from its
/// own fragment on each tick; a page reached by a cursor is static.
pub(crate) fn section(filter: &Filter, rows: &[LogEntry], zone: Zone, now: Option<Timestamp>) -> Markup {
    let mut html = Html::new();
    if filter.before.is_none() {
        html.raw("<section id=\"demon-logs\" hx-get=\"")
            .attr(&format!("/fragment/demon-logs?{}", filter.query_string()))
            .raw("\" hx-trigger=\"sse:tick\" hx-swap=\"outerHTML\">");
    } else {
        html.raw("<section id=\"demon-logs\">");
    }
    html.raw("<table><thead><tr><th>Time</th><th>Level</th><th>Module</th><th>Event</th><th>Team</th><th>Task</th><th>Message</th></tr></thead><tbody>");
    if rows.is_empty() {
        html.raw("<tr><td colspan=\"7\">No log rows for this filter.</td></tr>");
    }
    for entry in rows {
        render_row(&mut html, entry, zone, now);
    }
    html.raw("</tbody></table>");
    if let Some(smallest) = rows
        .iter()
        .map(LogEntry::id)
        .min()
        .filter(|_| u32::try_from(rows.len()) == Ok(PAGE_SIZE))
    {
        html.raw("<p><a href=\"/demon-logs?")
            .attr(&filter.query_string())
            .attr(&format!("&before={smallest}"))
            .raw("\">Older</a></p>");
    }
    html.raw("</section>");
    html.finish()
}

/// One row of the table: `data-id` is the row's ID and `data-level` its level, which the stylesheet colours.
fn render_row(html: &mut Html, entry: &LogEntry, zone: Zone, now: Option<Timestamp>) {
    let level = entry.level().as_str();
    html.raw("<tr data-id=\"")
        .attr(&entry.id().to_string())
        .raw("\" data-level=\"")
        .attr(level)
        .raw("\"><td>")
        .text(&shown(zone, entry.at(), now))
        .raw("</td><td><span class=\"level\">")
        .text(level)
        .raw("</span></td><td>")
        .text(entry.module())
        .raw("</td><td>")
        .text(entry.event().as_str())
        .raw("</td><td>");
    if let Some(team) = entry.team() {
        let team = team.to_string();
        html.raw("<a href=\"/team/")
            .attr(&team)
            .raw("\">")
            .text(&team)
            .raw("</a>");
    }
    html.raw("</td><td>");
    if let Some(task) = entry.task() {
        let task = task.to_string();
        html.raw("<a href=\"/task/")
            .attr(&task)
            .raw("\">")
            .text(&task)
            .raw("</a>");
    }
    html.raw("</td><td>").text(entry.message());
    if entry.count().get() > 1 {
        html.raw(" <span class=\"count\">×")
            .text(&entry.count().to_string())
            .raw("</span>");
    }
    html.raw("</td></tr>");
}

/// The name of `level` in the query string.
fn level_name(level: MinLevel) -> &'static str {
    match level {
        MinLevel::Warn => "warn",
        MinLevel::Info => "info",
        MinLevel::All => "all",
    }
}

/// The value of one hexadecimal digit, or `None` when `byte` is not one.
fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// The byte of the `%XX` escape that starts at `index` of `input`; `None` when there is no escape there.
fn escape_at(input: &[u8], index: usize) -> Option<u8> {
    let high = input.get(index + 1).copied().and_then(hex_digit)?;
    let low = input.get(index + 2).copied().and_then(hex_digit)?;
    Some(high * 16 + low)
}

/// `value` of a query string with its `%XX` escapes and `+` decoded; a malformed escape stays as it is.
///
/// # Errors
/// [`FilterError::Text`] when the decoded bytes are not UTF-8.
fn decode(value: &str) -> Result<String, FilterError> {
    let input = value.as_bytes();
    let mut bytes = Vec::with_capacity(input.len());
    let mut index = 0;
    while let Some(&byte) = input.get(index) {
        match (byte, escape_at(input, index)) {
            (b'%', Some(decoded)) => {
                bytes.push(decoded);
                index += 3;
            }
            (b'+', _) => {
                bytes.push(b' ');
                index += 1;
            }
            _ => {
                bytes.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8(bytes).map_err(|source| FilterError::Text { source })
}

/// The upper-case hexadecimal digit of `nibble`, which is below 16.
fn hex_char(nibble: u8) -> char {
    if nibble < 10 {
        char::from(b'0' + nibble)
    } else {
        char::from(b'A' + nibble - 10)
    }
}

/// `value` escaped for a query string: every byte but the unreserved ones (letters, digits, `-`, `_`, `.`, `~`)
/// becomes `%XX`.
fn encode(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push('%');
            encoded.push(hex_char(byte >> 4));
            encoded.push(hex_char(byte & 0x0f));
        }
    }
    encoded
}

/// The markup of a page whose history cannot be read: one line with the reason.
pub(crate) fn unavailable_markup(error: &LoadError) -> Markup {
    let mut html = Html::new();
    html.raw("<p>history unavailable: ").text(error.reason()).raw("</p>");
    html.finish()
}
