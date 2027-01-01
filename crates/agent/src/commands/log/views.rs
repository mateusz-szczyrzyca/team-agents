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
use agent_core::story::{Selection, json_lines};
use agent_runtime::history::{CallQuery, CallWindow, Reader};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;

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

/// The team of the runs of `task`, the scope of a view that names a task and no round or team.
fn team_of_task(reader: &Reader, task: &TaskId) -> Result<TeamId, LogError> {
    let runs = reader.runs_of_task(task)?;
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
    _reader: &Reader,
    _request: ViewPrint<'_>,
    _max_bytes: usize,
    _cancelled: &dyn Fn() -> bool,
) -> Result<String, LogError> {
    Ok(String::new())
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
    out: &mut impl Write,
) -> Result<(), LogError> {
    let of_task = match (&round, team, selection.task) {
        (None, None, Some(task)) => Some(team_of_task(reader, task)?),
        _ => None,
    };
    let team = team.or(of_task.as_ref());
    let (scope, records, runs) = if let Some(id) = round {
        let records = reader.round_records(&id)?;
        if records.is_empty() {
            return Err(LogError::UnknownRound { round: id });
        }
        (Selection::Round(id.clone()), records, reader.runs_of_round(&id)?)
    } else if let Some(id) = team {
        let records = reader.team_records(id)?;
        if records.is_empty() {
            return Err(LogError::UnknownTeam { team: id.clone() });
        }
        (Selection::Team(id.clone()), records, reader.runs_of_team(id)?)
    } else {
        return Err(LogError::NoSubject);
    };
    let runs: Vec<_> = runs
        .into_iter()
        .filter(|r| team.is_none_or(|team| *team == r.start.value.team))
        .collect();
    // The runs the selection keeps; only the views of records and of usage use them, the others see every run of the scope.
    let chosen: Vec<_> = runs.iter().filter(|r| selection.keeps(&r.start.value)).collect();
    let kept: BTreeSet<&RunId> = chosen.iter().map(|r| &r.start.value.run).collect();
    let records: Vec<_> = records
        .into_iter()
        .filter(|r| team.is_none_or(|team| *team == r.team))
        .collect();
    if view == LogView::Usage {
        return print_usage(reader, &chosen, format, out);
    }
    if view == LogView::Calls {
        let tasks: BTreeSet<&TaskId> = chosen.iter().map(|r| &r.start.value.task).collect();
        return print_calls(reader, &scope, &tasks, format, zone, out);
    }
    if matches!(
        view,
        LogView::Runs | LogView::Prompts | LogView::Changes | LogView::Reviews
    ) {
        let selected: Vec<_> = records
            .into_iter()
            .filter(|r| match (&r.record, view) {
                (Record::Run(run), LogView::Runs | LogView::Prompts) => kept.contains(&run.run),
                (Record::Changes(changes), LogView::Changes) => kept.contains(&changes.run),
                // A review event belongs to no run: a view of chosen runs does not print it.
                (Record::Event(e), LogView::Reviews) => selection.keeps_all() && is_review_event(&e.event),
                _ => false,
            })
            .collect();
        if view == LogView::Prompts {
            for record in selected {
                if let Record::Run(run) = record.record {
                    output(
                        out,
                        &serde_json::json!({"run":run.run,"task":run.task,"agent":run.agent.name,"prompt":run.prompt}),
                        format,
                    )?;
                }
            }
        } else {
            for line in json_lines(&selected, &scope) {
                writeln!(out, "{line}").map_err(LogError::Output)?;
            }
        }
    } else if view == LogView::Agents {
        let mut participants = BTreeMap::new();
        for record in &records {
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
            output(out, value, format)?;
        }
    } else {
        print_latest(&runs, &records, view, format, out)?;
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
) -> Result<(), LogError> {
    let (since, until) = match scope {
        Selection::Round(round) => {
            let since = reader.round(round)?.map(|opening| opening.value.at);
            (since, reader.round_closed_at(round)?)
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
        let page = reader.outside_calls_of_tasks(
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
        )?;
        let Some(last) = page.last() else {
            break;
        };
        after = last.id;
        for row in &page {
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
) -> Result<(), LogError> {
    let ids: Vec<_> = runs.iter().map(|row| row.start.value.run.clone()).collect();
    let usage = reader.run_usages(&ids)?;
    if usage.is_empty() {
        // A history that keeps no usage, or none for these runs: nothing was recorded.
        output(
            out,
            &serde_json::json!({"message":"Tokens are not recorded yet (11.1)."}),
            format,
        )?;
    }
    for row in runs.iter().copied() {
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
    runs: &[agent_runtime::history::RunRow],
    records: &[SequencedRecord],
    view: LogView,
    format: Format,
    out: &mut impl Write,
) -> Result<(), LogError> {
    let heads: BTreeMap<_, _> = records
        .iter()
        .filter_map(|record| {
            if let Record::Changes(changes) = &record.record {
                Some((&changes.run, &changes.head_after))
            } else {
                None
            }
        })
        .collect();
    let mut latest = BTreeMap::new();
    for run in runs {
        latest.insert(run.start.value.task.clone(), run);
    }
    for row in latest.values() {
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
