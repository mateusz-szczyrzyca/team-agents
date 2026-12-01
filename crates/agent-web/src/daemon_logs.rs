//! The daemon's log records of the history, newest first, for the `/demon-logs` page.

use std::path::Path;

use agent_core::local_time::Zone;
use agent_core::log::{LogEntry, LogLevel};
use agent_core::state::Timestamp;
use agent_runtime::history::{ReadError, Reader};

use crate::html::{Html, Markup};
use crate::when;

/// The number of records on one page of the log.
pub(crate) const PAGE_SIZE: usize = 200;

/// The lowest level a page shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MinLevel {
    /// Every record, `debug` included.
    All,
    /// The records of `info`, `warn` and `error`.
    Info,
    /// The records of `warn` and `error`.
    Warn,
}

impl MinLevel {
    /// Reads the `level` query value; an unknown or missing value shows every record.
    pub(crate) fn from_keyword(keyword: &str) -> Self {
        match keyword {
            "info" => Self::Info,
            "warn" => Self::Warn,
            _ => Self::All,
        }
    }

    /// The query value that selects this level.
    pub(crate) fn keyword(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Info => "info",
            Self::Warn => "warn",
        }
    }

    /// Whether a record of `level` is shown at this level.
    pub(crate) fn keeps(self, level: LogLevel) -> bool {
        match self {
            Self::All => true,
            Self::Info => LogLevel::Info.keeps(level),
            Self::Warn => LogLevel::Warn.keeps(level),
        }
    }
}

/// The filters and the page of the log, as the query string of the page says them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct View {
    /// The lowest level shown.
    pub(crate) level: MinLevel,
    /// The text a shown record contains, ignoring case; empty shows every text.
    pub(crate) text: String,
    /// The page shown, counted from one.
    pub(crate) page: usize,
}

impl View {
    /// Reads `level`, `q` and `page` from the query string; a missing or invalid value is its default.
    pub(crate) fn from_query(query: Option<&str>) -> Self {
        let mut view = Self {
            level: MinLevel::All,
            text: String::new(),
            page: 1,
        };
        for pair in query.unwrap_or_default().split('&') {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            match key {
                "level" => view.level = MinLevel::from_keyword(&percent_decode(value)),
                "q" => view.text = percent_decode(value),
                // A non-numeric page is the first page, and zero is the first page too.
                "page" => view.page = percent_decode(value).parse::<usize>().unwrap_or(1).max(1),
                _ => {}
            }
        }
        view
    }

    /// The query string that shows this view's filters on `page`, with the values percent-encoded.
    pub(crate) fn query(&self, page: usize) -> String {
        format!(
            "level={}&q={}&page={page}",
            self.level.keyword(),
            percent_encode(&self.text)
        )
    }
}

/// The records of `entries` that `view` shows, newest first.
pub(crate) fn select<'a>(entries: &'a [LogEntry], view: &View) -> Vec<&'a LogEntry> {
    let needle = view.text.to_lowercase();
    entries
        .iter()
        .rev()
        .filter(|entry| view.level.keeps(entry.level()))
        .filter(|entry| needle.is_empty() || matches_text(entry, &needle))
        .collect()
}

/// Whether the message, the event, the module, the team or the task of `entry` contains `needle`, which is lowercase.
fn matches_text(entry: &LogEntry, needle: &str) -> bool {
    entry.message().to_lowercase().contains(needle)
        || entry.event().as_str().contains(needle)
        || entry.module().to_lowercase().contains(needle)
        || entry
            .team()
            .is_some_and(|team| team.to_string().to_lowercase().contains(needle))
        || entry
            .task()
            .is_some_and(|task| task.to_string().to_lowercase().contains(needle))
}

/// The records of page `page` (counted from one) of `matching`, which is newest first.
pub(crate) fn page_of<'a>(matching: &[&'a LogEntry], page: usize) -> Vec<&'a LogEntry> {
    let start = page.saturating_sub(1).saturating_mul(PAGE_SIZE);
    matching.iter().skip(start).take(PAGE_SIZE).copied().collect()
}

/// The table of the records `view` shows, with its links to the other pages. Only the first page refreshes on ticks:
/// a page further back is a fixed view of older records.
pub(crate) fn block(entries: &[LogEntry], view: &View, zone: Zone, now: Option<Timestamp>) -> Markup {
    let matching = select(entries, view);
    let rows = page_of(&matching, view.page);
    let mut html = Html::new();
    if view.page == 1 {
        html.raw("<section id=\"daemon-logs\" hx-get=\"/fragment/daemon-logs?")
            .attr(&view.query(1))
            .raw("\" hx-trigger=\"sse:tick\" hx-swap=\"outerHTML\">");
    } else {
        html.raw("<section id=\"daemon-logs\">");
    }
    html.raw("<p>").text(&format!("{} records", matching.len())).raw("</p>");
    if rows.is_empty() {
        html.raw("<p>").text("No record matches the filters.").raw("</p>");
    } else {
        html.raw("<table><thead><tr><th>Time</th><th>Level</th><th>Event</th><th>Team</th><th>Task</th><th>Message</th></tr></thead><tbody>");
        for entry in &rows {
            log_row(&mut html, entry, zone, now);
        }
        html.raw("</tbody></table>");
    }
    html.raw("<nav class=\"pages\">");
    if view.page > 1 {
        html.raw("<a href=\"/demon-logs?")
            .attr(&view.query(view.page - 1))
            .raw("\">Newer</a> ");
    }
    if view.page.saturating_mul(PAGE_SIZE) < matching.len() {
        html.raw("<a href=\"/demon-logs?")
            .attr(&view.query(view.page + 1))
            .raw("\">Older</a>");
    }
    html.raw("</nav></section>");
    html.finish()
}

/// One record as a table row: its level is its colour, and its team and task link to their pages.
fn log_row(html: &mut Html, entry: &LogEntry, zone: Zone, now: Option<Timestamp>) {
    let level = entry.level().as_str();
    html.raw("<tr data-log=\"")
        .attr(&entry.id().to_string())
        .raw("\" data-level=\"")
        .attr(level)
        .raw("\" class=\"level level-")
        .attr(level)
        .raw("\"><td>")
        .text(&when::shown(zone, entry.at(), now))
        .raw("</td><td>")
        .text(level)
        .raw("</td><td>")
        .text(entry.event().as_str())
        .raw("</td><td>");
    if let Some(team) = entry.team() {
        html.raw("<a href=\"/team/")
            .attr(team.as_ref())
            .raw("\">")
            .text(team.as_ref())
            .raw("</a>");
    }
    html.raw("</td><td>");
    if let Some(task) = entry.task() {
        html.raw("<a href=\"/task/")
            .attr(task.as_ref())
            .raw("\">")
            .text(task.as_ref())
            .raw("</a>");
    }
    html.raw("</td><td>").text(entry.message()).raw("</td></tr>");
}

/// The form that sets the level and the text filters; it submits to the first page.
pub(crate) fn filter_form(view: &View) -> Markup {
    let mut html = Html::new();
    html.raw("<form class=\"log-filter\" method=\"get\" action=\"/demon-logs\"><label>Level <select name=\"level\">");
    for (value, label) in [("all", "All"), ("info", "Info and up"), ("warn", "Warn and up")] {
        html.raw("<option value=\"").attr(value).raw("\"");
        if view.level.keyword() == value {
            html.raw(" selected");
        }
        html.raw(">").text(label).raw("</option>");
    }
    html.raw("</select></label> <label>Text <input type=\"search\" name=\"q\" value=\"")
        .attr(&view.text)
        .raw("\"></label> <button type=\"submit\">Show</button></form>");
    html.finish()
}

/// Why the daemon log cannot be shown.
#[derive(Debug, thiserror::Error)]
pub(crate) enum LogsError {
    /// The history cannot be read.
    #[error("cannot read the daemon log of the history")]
    Read(#[from] ReadError),
    /// The task that reads the history ended without a result.
    #[error("cannot read the daemon log of the history")]
    Task(#[source] tokio::task::JoinError),
    /// The history's metadata cannot be read, so it is not known whether the history exists.
    #[error("cannot read the daemon log of the history")]
    Stat(#[source] std::io::Error),
}

/// Every record of `daemon_logs` in the history at `history`, in write order; empty when there is no history yet.
///
/// # Errors
/// [`LogsError::Stat`] when the history cannot be looked at, [`LogsError::Read`] when it exists but cannot be read.
pub(crate) fn entries_of(history: &Path) -> Result<Vec<LogEntry>, LogsError> {
    // A history that is not there is the specified start of a home. Any other failure to look at it means the
    // history cannot be read: it is not taken for an empty one.
    match history.try_exists() {
        Ok(true) => {}
        Ok(false) => return Ok(Vec::new()),
        Err(source) => return Err(LogsError::Stat(source)),
    }
    let reader = match Reader::open(history) {
        Ok(reader) => reader,
        // A history no daemon has written to yet has no daemon log.
        Err(ReadError::Empty { .. }) => return Ok(Vec::new()),
        Err(source) => return Err(LogsError::Read(source)),
    };
    Ok(reader.daemon_logs()?)
}

/// Percent-decodes a query value: `%XX` is the byte `XX` and `+` is a space. An escape that is not two hex digits is
/// kept as written. Bytes that are not UTF-8 become replacement characters: a query value only filters text.
fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while let Some(&byte) = bytes.get(index) {
        match byte {
            b'+' => out.push(b' '),
            b'%' => match bytes.get(index + 1..index + 3).and_then(hex_byte) {
                Some(value) => {
                    out.push(value);
                    index += 2;
                }
                None => out.push(b'%'),
            },
            other => out.push(other),
        }
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The byte two hex digits of `pair` stand for, if `pair` is two hex digits.
fn hex_byte(pair: &[u8]) -> Option<u8> {
    let text = std::str::from_utf8(pair).ok()?;
    u8::from_str_radix(text, 16).ok()
}

/// The upper-case hex digit of `nibble`, which is below 16: every value of it has a digit.
fn hex_digit(nibble: u8) -> char {
    char::from_digit(u32::from(nibble), 16).map_or('0', |digit| digit.to_ascii_uppercase())
}

/// Percent-encodes every byte of `raw` that is not an unreserved URL character.
fn percent_encode(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(char::from(byte)),
            _ => {
                out.push('%');
                out.push(hex_digit(byte >> 4));
                out.push(hex_digit(byte & 0x0F));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests;
