//! Runs outside an open round: nothing runs that `agent status --running` does not show, so the run of a task that is
//! in no open round is not started, and one that goes on is stopped, subject to the coordinator and compatibility
//! exceptions documented in the full guide.
//!
//! What is decided is in `agent_core::decide::visible::run_permit`; this finds the facts it needs in the state, stops
//! the run the way the human's stop does, and tells the log and the human.

use agent_core::decide::visible::{RunPermit, RunRole, run_permit};
use agent_core::ids::{RoundId, RunId, TaskId, TeamId};
use agent_core::kinds::Role;
use agent_core::log::LogEvent;
use agent_core::prompt::{HarnessPrompt, Variables, VariablesError};
use agent_core::state::{Round, Run, RunEnd, RunState, ShareState, StopCause, Team, Timestamp};
use agent_core::status::TaskStatus;
use agent_runtime::outside_round_notice::{self as notice, Record};
use agent_runtime::process::error_chain;

use super::{Owner, OwnerError, round_state};
use crate::daemon::control::{Steer, Step, decide};

/// When a run was found outside an open round.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum When {
    /// The run was about to start: it never did.
    Start,
    /// The run was going.
    Running,
}

impl When {
    /// The value of the field `when` of the log event.
    const fn as_str(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Running => "running",
        }
    }
}

/// The value of the `rounds` field of the log event: the rounds a run was to work for, or `none` when it had none of
/// its own.
pub(super) fn rounds_text(rounds: &[RoundId]) -> String {
    if rounds.is_empty() {
        return "none".to_owned();
    }
    rounds.iter().map(RoundId::as_str).collect::<Vec<_>>().join(",")
}

/// The prompt and the variables of the notice of a run stopped outside an open round: the one naming the rounds, or —
/// for a run with no round of its own — the one for an item that was delivered, taken by the lead or never given.
///
/// # Errors
/// [`VariablesError`] when a name or a value of the notice is not valid.
fn outside_round_notice(
    task: &TaskId,
    team: &TeamId,
    agent: &str,
    rounds: &[RoundId],
) -> Result<(HarnessPrompt, Variables), VariablesError> {
    if rounds.is_empty() {
        let values = Variables::new().with("agent", agent)?.with("team", team.to_string())?;
        return Ok((HarnessPrompt::NoticeRunOutsideRoundNone, values));
    }
    let values = Variables::new()
        .with("task", task.to_string())?
        .with("team", team.to_string())?
        .with("agent", agent)?
        .with("rounds", rounds_text(rounds))?;
    Ok((HarnessPrompt::NoticeRunOutsideRound, values))
}

/// Whether `task` of `team` is in an open round: a round of `rounds`, the ones its run works for, is open, or it holds
/// a share of an item whose round is open. An itemless open round covers every non-reviewer task.
pub(super) fn in_open_round(team: &Team, task: &TaskId, rounds: &[RoundId]) -> bool {
    let open = |round: Option<&Round>| round.is_some_and(Round::is_open);
    let itemless = team.find(task).is_some_and(|(role, _)| role != Role::Reviewer)
        && team.open_rounds().any(|round| round.item().is_none());
    itemless
        || rounds.iter().any(|id| open(team.round(id)))
        || team.shares().iter().any(|record| {
            matches!(record.state(), ShareState::Given { task: holder, .. } if holder == task)
                && open(team.round_of(record.id().item()))
        })
}

/// What the rule says of `task` of `team`, which works or would work for `rounds`: the coordinator may run anywhere,
/// and a team that has never had a round counts as being in an open round, so that a state written before rounds, in
/// which no task has one to name, goes on as it did. Idle members and workers may also run once while a round is open.
fn permit_of(team: &Team, task: &TaskId, rounds: &[RoundId], now: Timestamp, idle_minutes: u32) -> RunPermit {
    let role = if team
        .crew()
        .roster()
        .first()
        .is_some_and(|(_, member)| member.task() == task)
    {
        RunRole::Coordinator
    } else {
        RunRole::Other
    };
    run_permit(
        role,
        team.rounds().is_empty()
            || in_open_round(team, task, rounds)
            || first_run_in_open_team(team, task, now, idle_minutes),
    )
}

/// Idle members and workers may become available once while the team has an open round.
/// The exception covers that same running first run for at most `idle_minutes` minutes of the current run
/// (`0` gives no bound; #936), never a later queued run.
fn first_run_in_open_team(team: &Team, task: &TaskId, now: Timestamp, idle_minutes: u32) -> bool {
    team.open_rounds().next().is_some()
        && team.find(task).is_some_and(|(role, member)| {
            matches!(role, Role::Member | Role::Worker)
                && is_first_idle_run(member.runs())
                && within_idle_run_limit(member.current_run(), now, idle_minutes)
        })
}

/// Whether `current_run` is still within the `idle_minutes` bound at `now`: true when there is no current run yet,
/// when `idle_minutes` is `0`, or when `current_run` started less than `idle_minutes` minutes before `now`.
fn within_idle_run_limit(current_run: Option<&Run>, now: Timestamp, idle_minutes: u32) -> bool {
    let Some(run) = current_run else {
        return true;
    };
    idle_minutes == 0 || now.as_utc() - run.started_at().as_utc() < time::Duration::minutes(i64::from(idle_minutes))
}

/// Whether `runs` are still the task's first idle run: none yet, or one with no round that is running or that a signal
/// ended. A run a signal ended (a restart of the daemon kills its runs so) did not finish its work, so the run that
/// resumes it is the same first run (#557); a run that reported, hung, hit a limit or that the human stopped ends it.
fn is_first_idle_run(runs: &[Run]) -> bool {
    let Some((last, earlier)) = runs.split_last() else {
        return true;
    };
    earlier.iter().all(killed_idle) && ((last.is_running() && last.rounds().is_empty()) || killed_idle(last))
}

/// Whether `run` worked for no round and was ended by a signal, with no `STATUS:` line and no exit code.
fn killed_idle(run: &Run) -> bool {
    run.rounds().is_empty()
        && matches!(
            run.state(),
            RunState::Ended {
                end: RunEnd::NoStatus { exit_code: None },
                ..
            }
        )
}

impl Owner {
    /// What the rule says of the run of `task`, which works or would work for `rounds`, by the rounds of the task itself.
    ///
    /// # Errors
    /// [`OwnerError::LostTask`] when the task is not in the state; [`OwnerError::Clock`] when the clock's year is out
    /// of range.
    pub(super) fn run_permitted(&self, task: &TaskId, rounds: &[RoundId]) -> Result<RunPermit, OwnerError> {
        let found = self
            .parts
            .state
            .find_task(task)
            .ok_or_else(|| OwnerError::LostTask { task: task.clone() })?;
        let now = Timestamp::now(&self.parts.clock)?;
        let idle_minutes = self
            .parts
            .settings
            .config_for(found.team.repo())
            .limits()
            .idle_run_minutes;
        Ok(permit_of(found.team, task, rounds, now, idle_minutes))
    }

    /// What the rule says of the run of `task`, which works or would work for `rounds`. An investigator is in the rounds
    /// of the task that asked it: its permit is the one of its requester, by the rounds of the requester's last run.
    ///
    /// # Errors
    /// [`OwnerError::LostTask`] when the task is not in the state; [`OwnerError::Bus`] when the bus cannot tell who asked
    /// an investigator; [`OwnerError::Clock`] when the clock's year is out of range.
    pub(super) async fn run_permit_of(&self, task: &TaskId, rounds: &[RoundId]) -> Result<RunPermit, OwnerError> {
        let found = self
            .parts
            .state
            .find_task(task)
            .ok_or_else(|| OwnerError::LostTask { task: task.clone() })?;
        // The record of the investigation the task answers is what makes it an investigator's task.
        let Some(record) = found.team.investigations().iter().find(|record| &record.task == task) else {
            return self.run_permitted(task, rounds);
        };
        let asker = self
            .parts
            .bus
            .inv_get(record.id)
            .await
            .map_err(|source| OwnerError::Bus { source })?
            .from_task;
        let asker_rounds: Vec<RoundId> = found
            .team
            .find(&asker)
            .and_then(|(_, member)| member.runs().last().map(|run| run.rounds().to_vec()))
            .unwrap_or_default();
        let now = Timestamp::now(&self.parts.clock)?;
        let idle_minutes = self
            .parts
            .settings
            .config_for(found.team.repo())
            .limits()
            .idle_run_minutes;
        Ok(permit_of(found.team, &asker, &asker_rounds, now, idle_minutes))
    }

    /// A persisted claim remains effective until its pending in-round run appears in the saved task history.
    pub(super) async fn outside_round_notice_claimed(&self, task: &TaskId) -> Result<bool, OwnerError> {
        let Some(record) = notice::read(&self.parts.store.home().task_dir(task)).await? else {
            return Ok(false);
        };
        let found = self
            .parts
            .state
            .find_task(task)
            .ok_or_else(|| OwnerError::LostTask { task: task.clone() })?;
        Ok(!record
            .rearmed_by
            .is_some_and(|run| found.member.runs().iter().any(|entry| entry.id() == &run)))
    }

    /// Records a pending rearm before committing an actual in-round run; exemptions alone do not rearm notices.
    pub(super) async fn rearm_outside_round_notice(
        &self,
        task: &TaskId,
        run: &RunId,
        rounds: &[RoundId],
    ) -> Result<(), OwnerError> {
        let directory = self.parts.store.home().task_dir(task);
        let Some(mut record) = notice::read(&directory).await? else {
            return Ok(());
        };
        let found = self
            .parts
            .state
            .find_task(task)
            .ok_or_else(|| OwnerError::LostTask { task: task.clone() })?;
        let in_round = if let Some(investigation) = found.team.investigations().iter().find(|entry| &entry.task == task)
        {
            let requester = self
                .parts
                .bus
                .inv_get(investigation.id)
                .await
                .map_err(|source| OwnerError::Bus { source })?
                .from_task;
            let requester_rounds = round_state::rounds_for(&self.parts.state, &requester, None)?;
            in_open_round(found.team, &requester, &requester_rounds)
        } else {
            in_open_round(found.team, task, rounds)
        };
        if in_round {
            record.rearmed_by = Some(run.clone());
            notice::write(&directory, &record).await?;
        }
        Ok(())
    }

    /// Stops the run of `task`, or the start of it, because it is in no open round (`rounds` are the ones it was to work
    /// for): the task becomes `stopped` as the human's stop makes it, the log tells it, and the human is told once.
    ///
    /// # Errors
    /// [`OwnerError`] when the task is not in the state or the state cannot be saved.
    pub(super) async fn stop_outside_round(
        &mut self,
        task: &TaskId,
        rounds: &[RoundId],
        when: When,
    ) -> Result<(), OwnerError> {
        let located = self.locate(task)?;
        self.stop_the_run(task, &located.team).await?;
        self.record_outside_round_stop(task, rounds, when).await
    }

    /// Records a completed stop and claims its notice; stopping is separate so damaged notices cannot keep runs alive.
    async fn record_outside_round_stop(
        &mut self,
        task: &TaskId,
        rounds: &[RoundId],
        when: When,
    ) -> Result<(), OwnerError> {
        let located = self.locate(task)?;
        {
            let span = tracing::error_span!("task", team = %located.team, task = %task);
            let _entered = span.enter();
            tracing::info!(
                event = LogEvent::RunOutsideRound.as_str(),
                task = %task,
                team = %located.team,
                agent = %located.agent,
                rounds = %rounds_text(rounds),
                when = when.as_str(),
                "a run outside an open round was stopped"
            );
        }
        if !self.outside_round_notice_claimed(task).await? {
            notice::write(
                &self.parts.store.home().task_dir(task),
                &Record {
                    after: self.last_run_of(task),
                    rearmed_by: None,
                },
            )
            .await?;
            self.tell_outside_round(task, &located.team, &located.agent, rounds)
                .await;
        }
        Ok(())
    }

    /// Moves `task` to `stopped` the way a stop of the human does: a task with no run at once, a task with a run by
    /// stopping the run and waiting for its end.
    async fn stop_the_run(&mut self, task: &TaskId, team: &TeamId) -> Result<(), OwnerError> {
        let status = self.status_of(task)?;
        let now = Timestamp::now(&self.parts.clock)?;
        let mut events = Vec::new();
        let mut halted = Vec::new();
        match decide(Steer::Stop, status) {
            Step::Move(next) => self.move_task(
                task,
                team,
                Steer::Stop,
                next,
                Some(StopCause::OutsideRound),
                &mut events,
            )?,
            Step::Halt(halt) => {
                self.stop_causes.insert(task.clone(), StopCause::OutsideRound);
                self.halt(task, halt);
                halted.push(task.clone());
            }
            Step::Skip(_) => return Ok(()),
        }
        self.parts.state.record_activities(Timestamp::now(&self.parts.clock)?);
        self.save().await?;
        for event in events {
            self.publish(now, event);
        }
        self.publish_summary(now, team);
        self.settle_halted(&halted).await?;
        self.after_move(task, team, Steer::Stop)
    }

    /// Tells the human that the run of `task` was stopped: the notice for its rounds, or the one for a run with no
    /// round of its own. The second is only filed, not pushed: it is the normal wait of a member or a worker whose item
    /// is still to come, was delivered or was taken by the lead (the human, 21.12.2026). A notice that cannot be made is
    /// logged and dropped.
    pub(super) async fn tell_outside_round(&mut self, task: &TaskId, team: &TeamId, agent: &str, rounds: &[RoundId]) {
        let rendered = outside_round_notice(task, team, agent, rounds)
            .map_err(|error| error.to_string())
            .and_then(|(prompt, values)| {
                self.parts
                    .texts
                    .render(prompt, &values)
                    .map_err(|error| error.to_string())
            });
        match rendered {
            Ok(text) => {
                let (title, body) = text.split_once('\n').unwrap_or((text.as_str(), ""));
                if rounds.is_empty() {
                    self.deliver_filed_only(title, body, "run outside a round notice").await;
                } else {
                    self.deliver(title, body, "run outside a round notice").await;
                }
            }
            Err(error) => tracing::warn!(
                event = LogEvent::NotificationFailed.as_str(),
                task = %task,
                error = %error,
                "cannot render the notice of a run outside an open round"
            ),
        }
    }

    /// Stops again the tasks of `resumed`, which a resume has just queued, that the human was told were stopped outside
    /// an open round and still are in no open round, as their start would; the answer to the human names them. Any other
    /// resumed task is left to its start, which looks at the rounds once the team's own look has settled them.
    ///
    /// # Errors
    /// [`OwnerError`] as [`Owner::stop_outside_round`].
    pub(super) async fn stop_resumed_outside_rounds(&mut self, resumed: &[TaskId]) -> Result<Vec<TaskId>, OwnerError> {
        let mut outside = Vec::new();
        for task in resumed {
            if self.status_of(task)? != TaskStatus::Queued || !self.outside_round_notice_claimed(task).await? {
                continue;
            }
            let rounds = round_state::rounds_for(&self.parts.state, task, None)?;
            if self.run_permit_of(task, &rounds).await? == RunPermit::OutsideRound {
                self.stop_outside_round(task, &rounds, When::Start).await?;
                outside.push(task.clone());
            }
        }
        Ok(outside)
    }

    /// Stops every run of `team` whose task is in no open round and is not the coordinator.
    ///
    /// # Errors
    /// [`OwnerError`] as [`Owner::stop_outside_round`].
    pub(super) async fn stop_runs_outside_rounds(&mut self, team: &TeamId) -> Result<(), OwnerError> {
        let going: Vec<(TaskId, Vec<RoundId>)> = self.parts.state.team(team).map_or_else(Vec::new, |found| {
            found
                .crew()
                .roster()
                .into_iter()
                .map(|(_, member)| member)
                .chain(found.reviewers())
                .filter(|member| member.status() == TaskStatus::Running)
                .filter_map(|member| {
                    member
                        .current_run()
                        .map(|run| (member.task().clone(), run.rounds().to_vec()))
                })
                .collect()
        });
        let mut stopped = Vec::new();
        for (task, rounds) in going {
            // A run that is not this owner's, or that is being stopped already, is not stopped again.
            if !self.in_flight.contains(&task) || self.halts.contains_key(&task) {
                continue;
            }
            if self.run_permit_of(&task, &rounds).await? == RunPermit::OutsideRound {
                self.stop_the_run(&task, team).await?;
                stopped.push((task, rounds));
            }
        }
        // Finish every stop before notice I/O, and still report later stops if an earlier notice is damaged.
        let mut failure = None;
        for (task, rounds) in stopped {
            if let Err(error) = self.record_outside_round_stop(&task, &rounds, When::Running).await {
                if failure.is_none() {
                    failure = Some(error);
                } else {
                    // The first error is returned; subsequent failures must remain visible as well.
                    tracing::warn!(
                        event = LogEvent::NotificationFailed.as_str(),
                        task = %task,
                        error = %error_chain(&error),
                        "another outside-round stop notice could not be recorded"
                    );
                }
            }
        }
        failure.map_or(Ok(()), Err)
    }
}

#[cfg(test)]
pub(super) mod tests;
