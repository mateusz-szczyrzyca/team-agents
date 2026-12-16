//! Pool-worker tasks reconstructed from the append-only run history.

use std::collections::BTreeMap;

use crate::html::{Html, Markup};
use crate::when::shown;
use agent_core::ids::{AgentName, RoundId, TaskId, TeamId};
use agent_core::kinds::Role;
use agent_core::local_time::Zone;
use agent_core::state::{RunEnd, State, Timestamp};
use agent_core::status::RunOutcome;
use agent_runtime::history::{ReadError, Reader, RunRow};
use agent_runtime::store::Home;

/// One pool-worker task, spanning all of its worker runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WorkerTask {
    /// The task's stable link identity.
    pub(crate) task: TaskId,
    /// The worker that served the request.
    pub(crate) agent: AgentName,
    /// The requester's team.
    pub(crate) team: TeamId,
    /// The first worker run's start.
    pub(crate) started: Timestamp,
    /// The newest run's end, absent while that run is going.
    pub(crate) ended: Option<Timestamp>,
    /// The newest run's reported outcome, or failed for an abnormal end.
    pub(crate) outcome: Option<RunOutcome>,
}

impl WorkerTask {
    /// Whether a task is running or ended within the last two hours.
    pub(crate) fn recent(&self, now: Option<Timestamp>) -> bool {
        self.ended
            .is_none_or(|ended| now.is_some_and(|now| now.as_utc() - ended.as_utc() <= time::Duration::hours(2)))
    }

    /// The dashboard status of the latest run.
    pub(crate) fn status(&self) -> &'static str {
        use RunOutcome::{Done, Excluded, Failed, Questions, Sleeping};
        match (self.ended, self.outcome) {
            (None, _) => "running",
            (Some(_), Some(Done)) => "done",
            (Some(_), Some(Failed | Questions | Sleeping | Excluded) | None) => "failed",
        }
    }
}

/// Reads the worker tasks of a team, newest first.
///
/// # Errors
/// Returns the history reader's error when its rows cannot be read.
pub(crate) fn of_team(reader: &Reader, team: &TeamId) -> Result<Vec<WorkerTask>, ReadError> {
    collect(reader.runs_of_team(team)?)
}

/// Reads a task only when its history identifies it as a pool worker.
///
/// # Errors
/// Returns the history reader's error when its rows cannot be read.
pub(crate) fn of_task(reader: &Reader, task: &TaskId) -> Result<Option<WorkerTask>, ReadError> {
    Ok(collect(reader.runs_of_task(task)?)?.into_iter().next())
}

/// Aggregates runs ordered by start time, as returned by the reader.
fn collect(runs: Vec<RunRow>) -> Result<Vec<WorkerTask>, ReadError> {
    let mut tasks = BTreeMap::<TaskId, WorkerTask>::new();
    for row in runs.into_iter().filter(|row| row.start.value.role == Role::Worker) {
        let start = row.start.value;
        let agent = start.agent.name.parse().map_err(|source| ReadError::Value {
            table: "runs",
            column: "agent",
            key: start.run.to_string(),
            source: agent_runtime::history::ValueProblem::Name(source),
        })?;
        let ended = row.end.as_ref().map(|end| end.value.at);
        let outcome = row.end.map(|end| match end.value.end {
            RunEnd::Reported { outcome } => outcome,
            RunEnd::NoStatus { .. }
            | RunEnd::QuotaExhausted { .. }
            | RunEnd::RateLimited
            | RunEnd::Hung
            | RunEnd::TurnLimit
            | RunEnd::Stopped => RunOutcome::Failed,
        });
        let task = tasks.entry(start.task.clone()).or_insert(WorkerTask {
            task: start.task,
            agent,
            team: start.team,
            started: start.at,
            ended,
            outcome,
        });
        task.ended = ended;
        task.outcome = outcome;
    }
    let mut tasks: Vec<_> = tasks.into_values().collect();
    tasks.sort_by(|left, right| right.started.cmp(&left.started).then(left.task.cmp(&right.task)));
    Ok(tasks)
}

/// The history rows needed by one dashboard page.
#[derive(Debug)]
pub(crate) enum Scope {
    /// All worker tasks of the selected teams.
    Teams(Vec<TeamId>),
    /// Workers whose runs explicitly name this round.
    Round(RoundId),
    /// A worker task absent from the daemon state.
    Task(TaskId),
    /// The newest twenty tasks of a worker model.
    Agent(AgentName),
    /// Running worker tasks across the selected teams.
    Running(Vec<TeamId>),
}

/// Why optional pool history could not be read, with a path-free public message.
#[derive(Debug, thiserror::Error)]
pub(crate) enum LoadError {
    /// SQLite could not supply valid history rows.
    #[error("{}", crate::current_actions::read_reason(.0))]
    Read(#[from] ReadError),
    /// The presence of the optional history could not be determined.
    #[error("the history file cannot be inspected")]
    Inspect(#[from] std::io::Error),
    /// The blocking reader did not finish normally.
    #[error("reading the history failed")]
    Join(#[from] tokio::task::JoinError),
}

/// Reads pool history off the runtime, excluding roster tasks; absent or empty history means no workers.
///
/// # Errors
/// Returns a read error or a blocking-task failure.
pub(crate) async fn load(home: &Home, state: &State, scope: Scope) -> Result<Vec<WorkerTask>, LoadError> {
    let path = home.history_file();
    let mut tasks = tokio::task::spawn_blocking(move || -> Result<Vec<WorkerTask>, LoadError> {
        if matches!(&scope, Scope::Teams(teams) | Scope::Running(teams) if teams.is_empty()) {
            return Ok(Vec::new());
        }
        let Some(reader) = optional_reader(&path)? else {
            return Ok(Vec::new());
        };
        Ok(match scope {
            Scope::Teams(teams) => {
                let mut tasks = Vec::new();
                for team in teams {
                    tasks.extend(of_team(&reader, &team)?);
                }
                tasks.sort_by(|left, right| right.started.cmp(&left.started).then(left.task.cmp(&right.task)));
                tasks
            }
            Scope::Round(round) => collect(reader.runs_of_round(&round)?)?,
            Scope::Task(task) => of_task(&reader, &task)?.into_iter().collect(),
            Scope::Agent(agent) => {
                let mut tasks = collect(reader.runs_of_agent(&agent)?)?;
                tasks.truncate(20);
                tasks
            }
            Scope::Running(teams) => {
                let mut runs = Vec::new();
                for team in teams {
                    runs.extend(reader.running_runs_of_team(&team)?);
                }
                collect(runs)?
            }
        })
    })
    .await??;
    tasks.retain(|task| state.find_task(&task.task).is_none());
    Ok(tasks)
}

/// Opens optional history; a missing file or an empty database means there are no runs.
///
/// # Errors
/// Returns the history read failure or a failure to inspect the history path.
pub(crate) fn optional_reader(path: &std::path::Path) -> Result<Option<Reader>, LoadError> {
    match Reader::open(path) {
        Ok(reader) => Ok(Some(reader)),
        Err(ReadError::Empty { .. }) => Ok(None),
        Err(ReadError::Open { .. }) if !path.try_exists()? => Ok(None),
        Err(error) => Err(LoadError::Read(error)),
    }
}

/// A shared link whose dynamic path and label are escaped.
pub(crate) fn link(html: &mut Html, path: &str, label: &str) {
    html.raw("<a href=\"").attr(path).raw("\">").text(label).raw("</a>");
}

/// Task, role and agent cells, shared with the Teams now task rows.
pub(crate) fn identity(html: &mut Html, task: &WorkerTask, pool: &crate::pool::View) {
    html.raw("<td data-label=\"Task\">");
    link(html, &format!("/task/{}", task.task), task.task.as_str());
    html.raw("</td><td data-label=\"Role\">worker (pool)</td><td data-label=\"Agent\">");
    link(html, &format!("/model/{}", task.agent), task.agent.as_str());
    pool.detail(html, &task.task);
    html.raw("</td>");
}

/// The optional pool-worker table, or one warning when its history cannot be read.
pub(crate) fn block(
    workers: Result<&[WorkerTask], &LoadError>,
    zone: Zone,
    now: Option<Timestamp>,
    pool: &crate::pool::View,
) -> Markup {
    let mut html = Html::new();
    pool.warning(&mut html);
    match workers {
        Err(error) => {
            html.raw("<p>pool workers: the history cannot be read (")
                .text(&error.to_string())
                .raw(")</p>");
        }
        Ok([]) => {}
        Ok(tasks) => {
            html.raw("<section class=\"pool-workers\"><h2>Pool workers</h2><table><thead><tr><th>Task</th><th>Role</th><th>Agent</th><th>Started</th><th>Ended</th><th>Result</th><th>Team</th></tr></thead><tbody>");
            for task in tasks {
                html.raw("<tr data-role=\"worker\">");
                identity(&mut html, task, pool);
                html.raw("<td data-label=\"Started\">")
                    .text(&shown(zone, task.started, now))
                    .raw("</td><td data-label=\"Ended\">");
                if let Some(ended) = task.ended {
                    html.text(&shown(zone, ended, now));
                }
                html.raw("</td><td data-label=\"Result\">");
                crate::state_word::state_word(&mut html, task.status());
                html.raw("</td><td data-label=\"Team\">");
                link(&mut html, &format!("/team/{}", task.team), task.team.as_str());
                html.raw("</td></tr>");
            }
            html.raw("</tbody></table></section>");
        }
    }
    html.finish()
}

#[cfg(test)]
mod tests;
