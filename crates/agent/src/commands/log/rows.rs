//! CLI row predicates, separate from the preserved story command.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;

use agent_core::ids::SupervisorName;
use agent_core::ids::{AgentName, RoundId, RunId, TaskId, TeamId};
use agent_core::local_time::{TypedTime, Zone};
use agent_core::log::LogEntry;
use agent_core::log::{LogEvent, LogLevel, LogView};
use agent_core::protocol::{Client, Command, HistoryQuery, HistoryRequest, HistoryWindow, Reply};
use agent_core::state::Timestamp;
use agent_core::story::StepView;
use agent_runtime::history::{CallQuery, CallWindow, LogFilter, LogWindow, Reader};
use clap::Args;

use super::follow::Feed;
use super::wait::wait_line_in;
use super::{Format, LogError};
use crate::client::Connection;
use crate::commands::status::kind_of;
use crate::environment::RunEnvironment;

/// How long a follow waits before it reads the history again; shared by every follow of `agent log`.
pub(super) const FOLLOW_PAUSE: std::time::Duration = std::time::Duration::from_millis(100);

/// How `agent log --calls` prints each call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CallFormat {
    /// One line a call: time, tool, operation, task, code, outcome, duration and arguments, then the first line of a
    /// failed call's stderr.
    Lines,
    /// The whole row, as one JSON object a line.
    Json,
}

/// The newest lines `agent log` prints when `-n` names none.
const DEFAULT_LINES: u32 = 100;

/// The most rows one daemon history page of a follow reads.
const PAGE_ROWS: u32 = 1000;

/// The round or the team a print is about: `agent log` names one of them, or none for the daemon's rows of all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Scope {
    /// The round, when the command names one.
    pub(crate) round: Option<RoundId>,
    /// The team, when the command names one.
    pub(crate) team: Option<TeamId>,
}

/// The zones `agent log` uses: the machine's zone for reading a typed time without a zone, and the output zone
/// (`Zone::Utc` when `--utc` is given) for printing times.
#[derive(Debug, Clone, Copy)]
pub(crate) struct LogZones {
    /// The machine's zone, in which `--since` and `--until` without a zone are read.
    pub(crate) input: Zone,
    /// The zone in which the output's times are written.
    pub(crate) output: Zone,
}

/// Row arguments; their presence opts a scoped story into log queries.
#[derive(Debug, Args)]
pub(crate) struct RowArgs {
    /// Follow later rows once, in insertion order, across daemon restarts.
    #[arg(short = 'f', long)]
    follow: bool,

    /// Search recorded text as a literal phrase (FTS5), not an expression.
    #[arg(long)]
    grep: Option<String>,
    /// Database size, table counts and oldest record.
    #[arg(long)]
    stats: bool,
    /// Filter by task ID.
    #[arg(long)]
    task: Option<TaskId>,
    /// Filter by run ID.
    #[arg(long)]
    run: Option<RunId>,
    /// Filter by the run's agent.
    #[arg(long)]
    agent: Option<AgentName>,
    /// Exact severity: error, warn, info, debug.
    #[arg(long)]
    level: Option<LogLevel>,
    /// Exact daemon event name.
    #[arg(long)]
    event: Option<LogEvent>,
    /// Only the requests of this configured supervisor on the supervisor socket.
    #[arg(long, value_name = "NAME")]
    supervisor: Option<SupervisorName>,
    /// Include timestamps at or after this time: RFC 3339 with its zone, or a date and a time in this machine's time
    /// zone (`2026-11-21 17:29`, `2026-11-21T17:29:53`).
    #[arg(long, value_name = "TIME")]
    since: Option<TypedTime>,
    /// Include timestamps at or before this time, read as `--since` reads its time.
    #[arg(long, value_name = "TIME")]
    until: Option<TypedTime>,
    /// Maximum newest lines (default 100); zero prints none.
    #[arg(short = 'n')]
    limit: Option<u32>,
    /// Print one subject of the selected round or team.
    #[arg(long, requires = "what")]
    show: Option<LogView>,
}

impl RowArgs {
    /// Whether any row option was explicitly supplied.
    pub(crate) fn requested(&self) -> bool {
        self.follow
            || self.stats
            || self.grep.is_some()
            || self.task.is_some()
            || self.run.is_some()
            || self.agent.is_some()
            || self.level.is_some()
            || self.event.is_some()
            || self.supervisor.is_some()
            || self.since.is_some()
            || self.until.is_some()
            || self.limit.is_some()
            || self.show.is_some()
    }

    /// Prints the outside calls of the history at `path` that the row filters select, for `--calls`: the newest `-n`
    /// of them, or with `json` each whole; `-f` follows them.
    ///
    /// # Errors
    /// [`LogError::Time`] for a `--since` or `--until` that is no time, and what [`super::calls::print`] returns.
    pub(crate) fn print_calls(
        &self,
        path: &Path,
        format: CallFormat,
        zones: LogZones,
        out: &mut impl Write,
    ) -> Result<(), LogError> {
        let query = CallQuery {
            task: self.task.clone(),
            run: self.run.clone(),
            since: typed_time(self.since.as_ref(), "--since", zones.input)?,
            until: typed_time(self.until.as_ref(), "--until", zones.input)?,
            window: CallWindow::Newest(self.limit.unwrap_or(DEFAULT_LINES)),
        };
        let follow = if self.follow {
            super::calls::Follow::Keep
        } else {
            super::calls::Follow::Once
        };
        super::calls::print(path, &query, follow, format, zones.output, out)
    }

    /// Prints a bounded query of the directly opened history.
    ///
    /// In text, the rows of the scope and the steps of its runs are one text, the newest `limit` things of it.
    pub(crate) fn print(
        &self,
        path: &Path,
        socket: &Path,
        scope: Scope,
        format: Format,
        zones: LogZones,
        out: &mut impl Write,
    ) -> Result<(), LogError> {
        if self.show.is_none_or(|view| view == LogView::Log)
            && !self.stats
            && RunEnvironment::from_process().supervisor.is_some()
            && !path.exists()
        {
            return self.print_daemon(socket, scope, format, zones, out);
        }
        let Scope { round, team } = scope;
        let reader = Reader::open(path)?;
        if self.stats {
            writeln!(out, "{}", reader.statistics()?).map_err(LogError::Output)?;
            return out.flush().map_err(LogError::Output);
        }
        if let Some(view) = self.show.filter(|view| *view != LogView::Log) {
            let selection = super::views::RunSelection {
                task: self.task.as_ref(),
                run: self.run.as_ref(),
                agent: self.agent.as_ref(),
            };
            return super::views::print(
                &reader,
                round,
                team.as_ref(),
                selection,
                view,
                format,
                zones.output,
                out,
            );
        }
        let since = typed_time(self.since.as_ref(), "--since", zones.input)?;
        let until = typed_time(self.until.as_ref(), "--until", zones.input)?;
        let filter = LogFilter {
            grep: self.grep.clone(),
            team,
            round,
            task: self.task.clone(),
            run: self.run.clone(),
            agent: self.agent.clone(),
            level: self.level,
            event: self.event,
            since,
            until,
            supervisor: self.supervisor.clone(),
        };
        let limit = self.limit.unwrap_or(DEFAULT_LINES);
        let runtime = if self.follow {
            Some(
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(LogError::FollowRuntime)?,
            )
        } else {
            None
        };
        match format {
            Format::Json => follow_json(&reader, &filter, limit, runtime.as_ref(), zones.output, out),
            Format::Text(options) => {
                // A round or a team without `--follow` is told by its rows (`--show log`) or its story; the steps of
                // its runs are listed only for a run, a task or an agent, or when following.
                let steps = if self.follow || self.run.is_some() || self.task.is_some() || self.agent.is_some() {
                    options.steps
                } else {
                    StepView::LeftOut
                };
                let (mut feed, text) = Feed::open_in(&reader, filter, steps, limit, zones.output, options.prompts)?;
                out.write_all(text.as_bytes()).map_err(LogError::Output)?;
                out.flush().map_err(LogError::Output)?;
                let Some(runtime) = &runtime else {
                    return Ok(());
                };
                let mut waits = |round: &RoundId| runtime.block_on(wait_line_in(socket, round, zones.output));
                loop {
                    // SQLite and stdout stay outside the async runtime. Only the cancellable timer runs inside it.
                    runtime.block_on(async { tokio::time::sleep(FOLLOW_PAUSE).await });
                    let text = feed.poll(&reader, &mut waits)?;
                    out.write_all(text.as_bytes()).map_err(LogError::Output)?;
                    out.flush().map_err(LogError::Output)?;
                }
            }
        }
    }

    /// Prints a row query through the daemon's read-only `history` command, for a supervisor whose home has no
    /// `history.db`.
    fn print_daemon(
        &self,
        socket: &Path,
        scope: Scope,
        format: Format,
        zones: LogZones,
        out: &mut impl Write,
    ) -> Result<(), LogError> {
        let Scope { round, team } = scope;
        let base = HistoryQuery {
            grep: self.grep.clone(),
            team,
            round,
            task: self.task.clone(),
            run: self.run.clone(),
            agent: self.agent.clone(),
            level: self.level,
            event: self.event,
            since: typed_time(self.since.as_ref(), "--since", zones.input)?,
            until: typed_time(self.until.as_ref(), "--until", zones.input)?,
            supervisor: self.supervisor.clone(),
            window: HistoryWindow::Newest { limit: 0 },
        };
        let mut feed = if let Format::Text(options) = format {
            let steps = if self.follow || self.run.is_some() || self.task.is_some() || self.agent.is_some() {
                options.steps
            } else {
                StepView::LeftOut
            };
            Some(Feed::daemon(
                LogFilter::from(&base),
                steps,
                zones.output,
                options.prompts,
            ))
        } else {
            None
        };
        let limit = self.limit.unwrap_or(DEFAULT_LINES);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(LogError::FollowRuntime)?;
        let mut connection = runtime.block_on(Connection::connect(socket))?;
        let mut cursor = 0_i64;
        let mut window = HistoryWindow::Newest {
            limit: if self.follow && limit == 0 { 1 } else { limit },
        };
        let mut initial = true;
        loop {
            let query = HistoryQuery { window, ..base.clone() };
            let reply =
                runtime.block_on(connection.request(Client::Cli, Command::History(HistoryRequest { query })))?;
            let Reply::History {
                rows,
                runs,
                steps,
                usage,
            } = reply
            else {
                return Err(LogError::UnexpectedReply(kind_of(&reply)));
            };
            let entries = rows.into_iter().map(LogEntry::try_new).collect::<Result<Vec<_>, _>>()?;
            cursor = entries.iter().map(LogEntry::id).fold(cursor, i64::max);
            let skip = initial && self.follow && limit == 0;
            if let Some(feed) = &mut feed {
                let timed = feed.apply_daemon(runs, steps);
                let mut waits = BTreeMap::new();
                if !initial {
                    for row in entries.iter().filter(|row| row.event() == LogEvent::RunEnded) {
                        for round in row.rounds() {
                            let entry = waits.entry(round.clone());
                            entry.or_insert_with(|| runtime.block_on(wait_line_in(socket, round, zones.output)));
                        }
                    }
                }
                let timeline = feed.daemon_timeline(&entries, timed, usage, waits);
                let text = feed.render(&timeline, initial, limit);
                out.write_all(text.as_bytes()).map_err(LogError::Output)?;
            } else if !skip {
                for entry in &entries {
                    print_row(entry, format, zones.output, out)?;
                }
            }
            out.flush().map_err(LogError::Output)?;
            if !self.follow {
                return Ok(());
            }
            initial = false;
            runtime.block_on(async { tokio::time::sleep(FOLLOW_PAUSE).await });
            window = HistoryWindow::After {
                id: cursor,
                limit: PAGE_ROWS,
            };
        }
    }
}

/// The rows as JSON lines: the newest `limit`, then, when `runtime` is given, every row recorded after them.
fn follow_json(
    reader: &Reader,
    filter: &LogFilter,
    limit: u32,
    runtime: Option<&tokio::runtime::Runtime>,
    zone: Zone,
    out: &mut impl Write,
) -> Result<(), LogError> {
    let mut cursor = reader.log_cursor()?;
    let mut window = LogWindow::Newest(limit);
    loop {
        let rows = reader.log_rows(filter, window)?;
        for row in &rows {
            cursor = cursor.max(row.id());
            print_row(row, Format::Json, zone, out)?;
        }
        out.flush().map_err(LogError::Output)?;
        let Some(runtime) = runtime else {
            return Ok(());
        };
        runtime.block_on(async { tokio::time::sleep(FOLLOW_PAUSE).await });
        window = LogWindow::After {
            id: cursor,
            limit: 1000,
        };
    }
}

/// Reads the time typed for `flag` (`--since` or `--until`): none when the flag is not given.
///
/// # Errors
/// [`LogError::Time`] when the text is not a time that `zone` can read.
fn typed_time(typed: Option<&TypedTime>, flag: &'static str, zone: Zone) -> Result<Option<Timestamp>, LogError> {
    typed
        .map(|typed| typed.read_in(zone).map_err(|source| LogError::Time { flag, source }))
        .transpose()
}

/// Writes one row in the same format for the initial window and follow pages.
fn print_row(
    row: &agent_core::log::LogEntry,
    format: Format,
    zone: Zone,
    out: &mut impl Write,
) -> Result<(), LogError> {
    let text = match format {
        Format::Text(_) => format!(
            "{} {} {} {}",
            zone.stamp(row.at()),
            row.level(),
            row.event(),
            row.message()
        ),
        Format::Json => serde_json::json!({
            "id": row.id(), "first_at": row.first_at(), "at": row.at(), "level": row.level(),
            "event": row.event(), "module": row.module(), "team": row.team(), "rounds": row.rounds(),
            "task": row.task(), "run": row.run(), "message": row.message(), "fields": row.fields(),
            "count": row.count().get(), "cut": row.cut().to_string(),
        })
        .to_string(),
    };
    writeln!(out, "{text}").map_err(LogError::Output)
}
