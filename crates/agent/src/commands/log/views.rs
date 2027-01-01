//! Single-subject projections of validated history records.
use super::calls::CALLS_PAGE;
use super::calls::write_row;
use super::rows::CallFormat;
use super::{Format, LogError};
use agent_core::history::{EndKind, HistoryEvent, HowKind, Record, RunStart, SequencedRecord};
use agent_core::ids::{AgentName, RoundId, RunId, TaskId, TeamId};
use agent_core::kinds::Role;
use agent_core::local_time::Zone;
use agent_core::log::LogView;
use agent_core::state::RunEnd;
use agent_core::status::TaskStatus;
use agent_core::story::{Selection, StoryStop, try_json_lines};
use agent_runtime::history::{CallQuery, CallWindow, LogFilter, ReadError, Reader, RunRow};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Write};

/// The runs a view keeps: the runs of a task, a run or an agent; with none given, every run of the scope.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct RunSelection<'a> {
    /// Keep the runs of this task.
    pub(crate) task: Option<&'a TaskId>,
    /// Keep this run.
    pub(crate) run: Option<&'a RunId>,
    /// Keep the runs of this agent.
    pub(crate) agent: Option<&'a AgentName>,
}

impl RunSelection<'_> {
    /// Whether no predicate is given, so that the view prints what it prints for its scope.
    fn keeps_all(&self) -> bool {
        self.task.is_none() && self.run.is_none() && self.agent.is_none()
    }

    /// Whether the run that started as `start` is one the predicates select.
    fn keeps(&self, start: &RunStart) -> bool {
        self.task.is_none_or(|task| *task == start.task)
            && self.run.is_none_or(|run| *run == start.run)
            && self.agent.is_none_or(|agent| agent.as_str() == start.agent.name)
    }
}

/// The byte budget and cancellation probe of a bounded view.
#[derive(Clone, Copy)]
pub(crate) struct ViewBounds<'a> {
    /// The most bytes the view may write.
    max_bytes: usize,
    /// Whether the read was cancelled.
    cancelled: &'a dyn Fn() -> bool,
}

/// Why a bounded view stopped writing.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ViewStop {
    /// The text would pass the byte budget.
    TooLarge,
    /// The read was cancelled.
    Cancelled,
}

/// A writer that keeps the view's text up to `max_bytes` and stops when cancelled.
struct LimitedOut<'a> {
    /// The bytes written so far.
    text: Vec<u8>,
    /// The most bytes the view may write.
    max: usize,
    /// Whether the read was cancelled.
    cancelled: &'a dyn Fn() -> bool,
    /// Why writing stopped, if it did.
    stop: Option<ViewStop>,
}

impl io::Write for LimitedOut<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.stop.is_none() && (self.cancelled)() {
            self.stop = Some(ViewStop::Cancelled);
        }
        if self.stop.is_none() && self.text.len().saturating_add(bytes.len()) > self.max {
            self.stop = Some(ViewStop::TooLarge);
        }
        if self.stop.is_some() {
            return Err(io::Error::other("the view stopped"));
        }
        self.text.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The most history record bytes one bounded view may read for an answer budget of `max_bytes`.
fn record_limit(max_bytes: usize) -> usize {
    max_bytes
        .saturating_mul(super::RECORD_READ_FACTOR)
        .max(super::MIN_RECORD_READ_BYTES)
}

/// Maps a bounded history read failure to the log error of the view.
fn read_within(error: ReadError) -> LogError {
    match error {
        ReadError::TooLarge { .. } => LogError::RecordsTooLarge,
        ReadError::Cancelled => LogError::Cancelled,
        error => LogError::Read(error),
    }
}

/// The records of `selection`, bounded when `bounds` is given.
fn records_of(
    reader: &Reader,
    selection: &Selection,
    bounds: Option<ViewBounds<'_>>,
) -> Result<Vec<SequencedRecord>, LogError> {
    match bounds {
        Some(bounds) => reader
            .records_within(selection, record_limit(bounds.max_bytes), bounds.cancelled)
            .map_err(read_within),
        None => match selection {
            Selection::Round(round) => reader.round_records(round).map_err(LogError::Read),
            Selection::Team(team) => reader.team_records(team).map_err(LogError::Read),
        },
    }
}

/// The runs selected by `filter`, bounded when `bounds` is given.
fn runs_of(reader: &Reader, filter: &LogFilter, bounds: Option<ViewBounds<'_>>) -> Result<Vec<RunRow>, LogError> {
    match bounds {
        Some(bounds) => reader
            .runs_within(filter, record_limit(bounds.max_bytes), bounds.cancelled)
            .map_err(read_within),
        None => match (&filter.round, &filter.task, &filter.team) {
            (Some(round), _, _) => reader.runs_of_round(round).map_err(LogError::Read),
            (_, Some(task), _) => reader.runs_of_task(task).map_err(LogError::Read),
            (_, _, Some(team)) => reader.runs_of_team(team).map_err(LogError::Read),
            _ => Ok(Vec::new()),
        },
    }
}

/// Refuses the view when its read was cancelled.
fn check_cancel(bounds: Option<ViewBounds<'_>>) -> Result<(), LogError> {
    bounds
        .filter(|bounds| (bounds.cancelled)())
        .map_or(Ok(()), |_| Err(LogError::Cancelled))
}

/// The team of the runs of `task`, the scope of a view that names a task and no round or team.
fn team_of_task(reader: &Reader, task: &TaskId, bounds: Option<ViewBounds<'_>>) -> Result<TeamId, LogError> {
    let filter = LogFilter {
        task: Some(task.clone()),
        ..LogFilter::default()
    };
    let runs = runs_of(reader, &filter, bounds)?;
    runs.first()
        .map(|row| row.start.value.team.clone())
        .ok_or_else(|| LogError::UnknownTask { task: task.clone() })
}

/// One `--show` view to print, with its scope, selection, format and zone.
#[derive(Clone)]
pub(crate) struct ViewPrint<'a> {
    /// The round to show, or none.
    pub(crate) round: Option<RoundId>,
    /// The team to show, or none.
    pub(crate) team: Option<&'a TeamId>,
    /// The runs the view keeps.
    pub(crate) selection: RunSelection<'a>,
    /// Which view.
    pub(crate) view: LogView,
    /// How to print it.
    pub(crate) format: Format,
    /// The zone in which the view writes its times.
    pub(crate) zone: Zone,
}

/// Prints `request` within `max_bytes`, stopping when `cancelled` returns true.
///
/// # Errors
/// As [`print`], and [`LogError::TooLarge`] or [`LogError::Cancelled`] when the view stops early.
pub(crate) fn print_within(
    reader: &Reader,
    request: ViewPrint<'_>,
    max_bytes: usize,
    cancelled: &dyn Fn() -> bool,
) -> Result<String, LogError> {
    print_bounded(
        reader,
        request.round,
        request.team,
        request.selection,
        request.view,
        request.format,
        request.zone,
        max_bytes,
        cancelled,
    )
}

/// Prints one view within `max_bytes`, stopping when `cancelled` returns true.
///
/// # Errors
/// As [`print`], and [`LogError::TooLarge`] or [`LogError::Cancelled`] when the view stops early.
#[expect(
    clippy::too_many_arguments,
    reason = "each argument is one scope or output choice of `agent log`; the caller passes them as parsed"
)]
pub(crate) fn print_bounded(
    reader: &Reader,
    round: Option<RoundId>,
    team: Option<&TeamId>,
    selection: RunSelection<'_>,
    view: LogView,
    format: Format,
    zone: Zone,
    max_bytes: usize,
    cancelled: &dyn Fn() -> bool,
) -> Result<String, LogError> {
    let mut out = LimitedOut {
        text: Vec::new(),
        max: max_bytes,
        cancelled,
        stop: None,
    };
    let bounds = Some(ViewBounds { max_bytes, cancelled });
    let result = print(reader, round, team, selection, view, format, zone, bounds, &mut out);
    if let Some(stop) = out.stop {
        return Err(match stop {
            ViewStop::TooLarge => LogError::TooLarge,
            ViewStop::Cancelled => LogError::Cancelled,
        });
    }
    result?;
    String::from_utf8(out.text).map_err(|error| LogError::Output(io::Error::new(io::ErrorKind::InvalidData, error)))
}

/// Prints one projection. All source records are validated by the history reader.
///
/// With neither `round` nor `team`, the scope is the team of the runs of `selection.task`; `selection` keeps the
/// records of the runs it selects.
#[expect(
    clippy::too_many_arguments,
    reason = "each argument is one scope or output choice of `agent log`; the caller passes them as parsed"
)]
pub(crate) fn print(
    reader: &Reader,
    round: Option<RoundId>,
    team: Option<&TeamId>,
    selection: RunSelection<'_>,
    view: LogView,
    format: Format,
    zone: Zone,
    bounds: Option<ViewBounds<'_>>,
    out: &mut impl Write,
) -> Result<(), LogError> {
    let of_task = match (&round, team, selection.task) {
        (None, None, Some(task)) => Some(team_of_task(reader, task, bounds)?),
        _ => None,
    };
    let team = team.or(of_task.as_ref());
    let (scope, records, runs) = if let Some(id) = round {
        let scope = Selection::Round(id.clone());
        let records = records_of(reader, &scope, bounds)?;
        if records.is_empty() {
            return Err(LogError::UnknownRound { round: id });
        }
        let filter = LogFilter {
            round: Some(id),
            ..LogFilter::default()
        };
        (scope, records, runs_of(reader, &filter, bounds)?)
    } else if let Some(id) = team {
        let scope = Selection::Team(id.clone());
        let records = records_of(reader, &scope, bounds)?;
        if records.is_empty() {
            return Err(LogError::UnknownTeam { team: id.clone() });
        }
        let filter = LogFilter {
            team: Some(id.clone()),
            ..LogFilter::default()
        };
        (scope, records, runs_of(reader, &filter, bounds)?)
    } else {
        return Err(LogError::NoSubject);
    };
    let runs: Vec<_> = runs
        .into_iter()
        .filter(|r| team.is_none_or(|team| *team == r.start.value.team))
        .collect();
    check_cancel(bounds)?;
    // The runs the selection keeps; only the views of records and of usage use them, the others see every run of the scope.
    let chosen: Vec<_> = runs.iter().filter(|r| selection.keeps(&r.start.value)).collect();
    check_cancel(bounds)?;
    let kept: BTreeSet<&RunId> = chosen.iter().map(|r| &r.start.value.run).collect();
    let records: Vec<_> = records
        .into_iter()
        .filter(|r| team.is_none_or(|team| *team == r.team))
        .collect();
    check_cancel(bounds)?;
    if view == LogView::Usage {
        return print_usage(reader, &chosen, format, out, bounds);
    }
    if view == LogView::Calls {
        let tasks: BTreeSet<&TaskId> = chosen.iter().map(|r| &r.start.value.task).collect();
        return print_calls(reader, &scope, &tasks, format, zone, out, bounds);
    }
    if matches!(
        view,
        LogView::Runs | LogView::Prompts | LogView::Changes | LogView::Reviews
    ) {
        let selected: Vec<_> = records
            .into_iter()
            .take_while(|_| check_cancel(bounds).is_ok())
            .filter(|r| match (&r.record, view) {
                (Record::Run(run), LogView::Runs | LogView::Prompts) => kept.contains(&run.run),
                (Record::Changes(changes), LogView::Changes) => kept.contains(&changes.run),
                // A review event belongs to no run: a view of chosen runs does not print it.
                (Record::Event(e), LogView::Reviews) => selection.keeps_all() && is_review_event(&e.event),
                _ => false,
            })
            .collect();
        check_cancel(bounds)?;
        if view == LogView::Prompts {
            for record in selected {
                check_cancel(bounds)?;
                if let Record::Run(run) = record.record {
                    output(
                        out,
                        &serde_json::json!({"run":run.run,"task":run.task,"agent":run.agent.name,"prompt":run.prompt}),
                        format,
                    )?;
                }
            }
        } else {
            let max_bytes = bounds.map_or(usize::MAX, |bounds| bounds.max_bytes);
            let never = || false;
            let cancelled: &dyn Fn() -> bool = match bounds {
                Some(bounds) => bounds.cancelled,
                None => &never,
            };
            let text = try_json_lines(&selected, &scope, max_bytes, cancelled).map_err(|stop| match stop {
                StoryStop::TooLarge => LogError::TooLarge,
                StoryStop::Cancelled => LogError::Cancelled,
            })?;
            out.write_all(text.as_bytes()).map_err(LogError::Output)?;
        }
    } else if view == LogView::Agents {
        let mut participants = BTreeMap::new();
        for record in &records {
            check_cancel(bounds)?;
            if let Record::Team(start) = &record.record {
                for entry in &start.plan {
                    if matches!(scope, Selection::Team(_))
                        || runs
                            .iter()
                            .any(|run| run.start.value.agent.name == entry.agent.as_str())
                    {
                        participants.insert(entry.agent.to_string(),serde_json::json!({"agent":entry.agent,"role":entry.role,"how":entry.how.kind().to_string()}));
                    }
                }
            }
        }
        for record in &records {
            check_cancel(bounds)?;
            if let Record::Event(event) = &record.record
                && let HistoryEvent::ReviewAsked { reviewer, among, .. } = &event.event
            {
                participants.insert(
                    reviewer.to_string(),
                    serde_json::json!({"agent":reviewer,"role":Role::Reviewer,"how":HowKind::Drawn.to_string(),"among":among}),
                );
            }
        }
        for value in participants.values() {
            check_cancel(bounds)?;
            output(out, value, format)?;
        }
    } else {
        print_latest(&runs, &records, view, format, out, bounds)?;
    }
    out.flush().map_err(LogError::Output)
}

/// Prints the outside calls of the tasks in `tasks`, oldest first. A round asks for the calls from its opening to its
/// close (its `round_closed` record), with no upper bound while the round is still open; a team asks for all of them.
///
/// # Errors
/// [`LogError::Read`] when the history cannot be read, [`LogError::Output`] when `out` refuses the text.
fn print_calls(
    reader: &Reader,
    scope: &Selection,
    tasks: &BTreeSet<&TaskId>,
    format: Format,
    zone: Zone,
    out: &mut impl Write,
    bounds: Option<ViewBounds<'_>>,
) -> Result<(), LogError> {
    let (since, until) = match scope {
        Selection::Round(round) => {
            let since = reader
                .round(round)
                .map_err(read_within)?
                .map(|opening| opening.value.at);
            (since, reader.round_closed_at(round).map_err(read_within)?)
        }
        Selection::Team(_) => (None, None),
    };
    let calls_format = match format {
        Format::Json => CallFormat::Json,
        Format::Text(_) => CallFormat::Lines,
    };
    let tasks: Vec<TaskId> = tasks.iter().map(|task| (*task).clone()).collect();
    // One query reads a page of the calls of all the tasks, oldest first; the next page starts after its last call.
    let mut after = 0;
    loop {
        check_cancel(bounds)?;
        let page = reader
            .outside_calls_of_tasks(
                &tasks,
                &CallQuery {
                    task: None,
                    run: None,
                    since,
                    until,
                    window: CallWindow::After {
                        after,
                        limit: CALLS_PAGE,
                    },
                },
            )
            .map_err(read_within)?;
        let Some(last) = page.last() else {
            break;
        };
        after = last.id;
        for row in &page {
            check_cancel(bounds)?;
            write_row(row, calls_format, zone, out)?;
        }
    }
    out.flush().map_err(LogError::Output)
}

/// Prints the usage of `runs`: one row for each run that has usage, with each part its CLI did not tell as null, or
/// the notice that nothing was recorded when none of them has any.
fn print_usage(
    reader: &Reader,
    runs: &[&agent_runtime::history::RunRow],
    format: Format,
    out: &mut impl Write,
    bounds: Option<ViewBounds<'_>>,
) -> Result<(), LogError> {
    let ids: Vec<_> = runs.iter().map(|row| row.start.value.run.clone()).collect();
    let usage = reader.run_usages(&ids).map_err(read_within)?;
    if usage.is_empty() {
        // A history that keeps no usage, or none for these runs: nothing was recorded.
        output(
            out,
            &serde_json::json!({"message":"Tokens are not recorded yet (11.1)."}),
            format,
        )?;
    }
    for row in runs.iter().copied() {
        check_cancel(bounds)?;
        let Some(told) = usage.get(&row.start.value.run) else {
            continue;
        };
        output(
            out,
            &serde_json::json!({
                "run": row.start.value.run, "task": row.start.value.task, "agent": row.start.value.agent.name,
                "first_context": told.first_context, "last_context": told.last_context,
                "tokens_written": told.tokens_written, "cost_usd": told.cost_usd,
            }),
            format,
        )?;
    }
    out.flush().map_err(LogError::Output)
}

/// Finding evidence and review reports belong to the review projection.
fn is_review_event(event: &HistoryEvent) -> bool {
    matches!(
        event,
        HistoryEvent::ReviewAsked { .. }
            | HistoryEvent::ReviewSubmitted { .. }
            | HistoryEvent::FindingExplained { .. }
            | HistoryEvent::FindingAccepted { .. }
            | HistoryEvent::FindingRejected { .. }
            | HistoryEvent::FindingRaised { .. }
            | HistoryEvent::SecondOpinionAsked { .. }
            | HistoryEvent::SecondOpinionEnded { .. }
            | HistoryEvent::FindingConfirmed { .. }
            | HistoryEvent::FindingNotConfirmed { .. }
    )
}

/// Writes a projection row without mixing diagnostics into stdout.
fn output(out: &mut impl Write, value: &serde_json::Value, format: Format) -> Result<(), LogError> {
    match format {
        Format::Json => writeln!(out, "{value}"),
        Format::Text(_) => writeln!(out, "{value:#}"),
    }
    .map_err(LogError::Output)
}

/// Projects the most recent recorded run of each task.
fn print_latest(
    runs: &[RunRow],
    records: &[SequencedRecord],
    view: LogView,
    format: Format,
    out: &mut impl Write,
    bounds: Option<ViewBounds<'_>>,
) -> Result<(), LogError> {
    let heads: BTreeMap<_, _> = records
        .iter()
        .take_while(|_| check_cancel(bounds).is_ok())
        .filter_map(|record| {
            if let Record::Changes(changes) = &record.record {
                Some((&changes.run, &changes.head_after))
            } else {
                None
            }
        })
        .collect();
    check_cancel(bounds)?;
    let mut latest = BTreeMap::new();
    for run in runs {
        check_cancel(bounds)?;
        latest.insert(run.start.value.task.clone(), run);
    }
    for row in latest.values() {
        check_cancel(bounds)?;
        let run = &row.start.value;
        let value = if view == LogView::Tasks {
            serde_json::json!({"task":run.task,"agent":run.agent.name,"role":run.role,"status":row.end.as_ref().map_or_else(|| TaskStatus::Running.to_string(), |end| match &end.value.end { RunEnd::Reported { outcome } => outcome.to_string(), other => EndKind::of(other).to_string() }),"end":row.end.as_ref().map(|end| &end.value.end)})
        } else {
            serde_json::json!({"task":run.task,"worktree":run.worktree,"branch":run.branch,"head":heads.get(&run.run).and_then(|head| head.as_ref()).or_else(|| row.launch.as_ref().and_then(|launch| launch.value.head.as_ref()))})
        };
        output(out, &value, format)?;
    }
    Ok(())
}
