//! The wait of a round whose task the human paused: the task, and when it was paused, also after a restart of the daemon.

use std::collections::HashMap;

use agent_core::history::{HistoryEvent, Record};
use agent_core::ids::{TaskId, TeamId};
use agent_core::log::LogEvent;
use agent_core::protocol::ControlAction;
use agent_core::state::{Round, Team, Timestamp};
use agent_core::status::TaskStatus;
use agent_runtime::history::{ReadError, Reader};
use agent_runtime::process::error_chain;

use crate::daemon::control::Halt;
use crate::daemon::owner::Owner;

/// The task of a round that the human paused and that holds the round: only `agent unpause` advances it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::daemon::owner) struct PausedTask {
    /// The paused task.
    task: TaskId,
    /// When the human paused it, or `None` when that is not known.
    paused_at: Option<Timestamp>,
}

impl Owner {
    /// The task `round` waits to be unpaused, or `None` when it waits for anybody else: as for a stopped task, everything
    /// that holds the round must be a task the human paused. A task the harness paused is the human's as it was.
    pub(in crate::daemon::owner) fn paused_task(&self, team: &Team, round: &Round) -> Option<PausedTask> {
        let member = Self::sole_hold(team, round, |member| {
            member.status() == TaskStatus::Paused && self.human_pauses.contains_key(member.task())
        })?;
        Some(PausedTask {
            task: member.task().clone(),
            paused_at: self.human_pauses.get(member.task()).copied().flatten(),
        })
    }

    /// The wait line of a round that waits for `paused` to be unpaused; `now` is when it was looked at, `None` when the clock
    /// cannot be read, which shows the moment with its date.
    pub(in crate::daemon::owner) fn unpause_line(&self, paused: &PausedTask, now: Option<Timestamp>) -> String {
        let at = paused.paused_at.map(|at| self.local_moment(at, now));
        agent_core::decide::wait::unpause_line(&paused.task, at.as_deref())
    }

    /// When the human pauses `task`: now, or `None` when the clock cannot be read, which is logged; the pause holds anyway.
    pub(in crate::daemon::owner) fn pause_moment(&self, task: &TaskId) -> Option<Timestamp> {
        Timestamp::now(&self.parts.clock)
            .inspect_err(|error| {
                tracing::warn!(
                    event = LogEvent::DaemonTaskFailed.as_str(),
                    task = %task,
                    operation = "pause_moment",
                    error = %error,
                );
            })
            .ok()
    }

    /// Notes the pause of the human that the end of a run of `task` at `at` carried out: `halt` was asked of the run, and
    /// the task is `status` after it.
    pub(in crate::daemon::owner) fn note_human_pause(
        &mut self,
        task: &TaskId,
        halt: Option<Halt>,
        status: TaskStatus,
        at: Timestamp,
    ) {
        if matches!(halt, Some(Halt::Pause)) && status == TaskStatus::Paused {
            self.human_pauses.insert(task.clone(), Some(at));
        }
    }

    /// Reads back from the history the pauses of the human that hold the paused tasks of the state, when the daemon starts:
    /// a paused task whose last control in the history is a pause is paused by the human, since then. A history that cannot
    /// be read is logged, and those tasks wait for the human as they did before.
    pub(in crate::daemon::owner) async fn load_human_pauses(&mut self) {
        let path = self.parts.store.home().history_file();
        let held: HashMap<TeamId, Vec<TaskId>> = self
            .parts
            .state
            .teams()
            .iter()
            .filter_map(|team| {
                let tasks: Vec<TaskId> = team
                    .crew()
                    .roster()
                    .into_iter()
                    .map(|(_, member)| member)
                    .chain(team.reviewers())
                    .filter(|member| member.status() == TaskStatus::Paused)
                    .map(|member| member.task().clone())
                    .collect();
                (!tasks.is_empty()).then(|| (team.id().clone(), tasks))
            })
            .collect();
        if held.is_empty() || !path.exists() {
            return;
        }
        let read = tokio::task::spawn_blocking(move || {
            let reader = Reader::open(&path)?;
            let mut found = HashMap::new();
            for (team, tasks) in held {
                found.extend(last_pauses(&reader, &team, &tasks)?);
            }
            Ok::<_, ReadError>(found)
        })
        .await;
        match read {
            Ok(Ok(found)) => self.human_pauses.extend(found),
            Ok(Err(error)) => tracing::warn!(
                event = LogEvent::HistoryRecordIncomplete.as_str(),
                error = %error_chain(&error),
                "the pauses of the human could not be read back from the history"
            ),
            Err(error) => tracing::warn!(
                event = LogEvent::HistoryRecordIncomplete.as_str(),
                error = %error,
                "the reading of the pauses of the human did not finish"
            ),
        }
    }
}

/// The tasks among `tasks` of `team` whose last control of the human in the history is a pause, with when it was made.
///
/// # Errors
/// [`ReadError`] when the records of the team cannot be read.
fn last_pauses(
    reader: &Reader,
    team: &TeamId,
    tasks: &[TaskId],
) -> Result<HashMap<TaskId, Option<Timestamp>>, ReadError> {
    let mut last: HashMap<TaskId, (ControlAction, Timestamp)> = HashMap::new();
    for record in reader.team_records(team)? {
        let Record::Event(event) = record.record else {
            continue;
        };
        let HistoryEvent::Controlled {
            action, tasks: reached, ..
        } = event.event
        else {
            continue;
        };
        for task in reached.into_iter().filter(|task| tasks.contains(task)) {
            last.insert(task, (action, event.at));
        }
    }
    Ok(last
        .into_iter()
        .filter(|(_, (action, _))| *action == ControlAction::Pause)
        .map(|(task, (_, at))| (task, Some(at)))
        .collect())
}
