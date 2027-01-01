//! The owner's side of the controls: `stop`, `pause`, `unpause`, `resume` and `say` for a task or a team.
//!
//! Each task of the target is looked at by itself (`control::decide`): a task with no run going changes its status at
//! once, a task with a run going has the run stopped, and the end of the run sets the status — the owner waits for that
//! before it answers, so a client that has its answer sees the status it asked for. What was reached is recorded where a
//! person looks: the event, the activity log of each task, with the client that did it.

use std::time::Instant;

use agent_core::cli::ActivityEvent;
use agent_core::decide::control::DecidedBy;
use agent_core::history::CheckpointCause;
use agent_core::history::HistoryEvent;
use agent_core::hostctl::{HOUR, NOTIFY_PER_HOUR};
use agent_core::ids::{AgentName, ItemId, TaskId, TeamId};
use agent_core::kinds::Role;
use agent_core::log::LogEvent;
use agent_core::protocol::{
    Client, ControlAction, ControlRequest, EventKind, Failure, FailureKind, Reply, SayRequest, Target,
};
use agent_core::state::{RunEnd, StopCause, Timestamp};
use agent_core::status::TaskStatus;
use agent_runtime::agentbus::{Outgoing, Recipient};
use agent_runtime::outside_round_notice as notice;
use agent_runtime::process::error_chain;

use super::teams::Look;
use super::{Owner, OwnerError, round_state};
use crate::daemon::control::{Halt, Skipped, Steer, Step, decide};
use crate::daemon::team::Why;

/// The name the human's messages carry on the bus.
const HUMAN: &str = "human";

/// Whose tasks a team target reaches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reach {
    /// The crew of the team and the reviewers of its pull requests.
    CrewAndReviewers,
    /// The crew of the team.
    Crew,
}

/// A task of a target, with its team.
struct Aimed {
    /// The task.
    task: TaskId,
    /// Its team.
    team: TeamId,
}

impl Owner {
    // ---- stop, pause, unpause, resume -----------------------------------------------------------------------

    /// Carries out `steer` on `target`; the answer names the tasks it reached, or is the refusal when it reached none.
    ///
    /// # Errors
    /// [`OwnerError`] when the state cannot be saved.
    pub(super) async fn control_request(
        &mut self,
        client: &Client,
        steer: Steer,
        target: &Target,
        decided_by: DecidedBy,
    ) -> Result<Result<Reply, Failure>, OwnerError> {
        if steer == Steer::Stop
            && let Target::Task(task) = target
            && let Some(answer) = self.stop_worker_task(task)
        {
            return Ok(answer.map(|(reply, _ack)| reply));
        }
        let aimed = match self.aim(target, Reach::CrewAndReviewers) {
            Ok(aimed) => aimed,
            Err(failure) => return Ok(Err(failure)),
        };
        let now = Timestamp::now(&self.parts.clock)?;
        let mut reached = Vec::new();
        let mut halted = Vec::new();
        let mut skipped = Vec::new();
        let mut events = Vec::new();
        for Aimed { task, team } in &aimed {
            let status = self.status_of(task)?;
            match decide(steer, status) {
                Step::Move(next) => {
                    let stop_cause = (steer == Steer::Stop).then_some(StopCause::Human);
                    self.move_task(task, team, steer, next, stop_cause, &mut events)?;
                    if steer == Steer::Resume && matches!(target, Target::Task(_)) {
                        self.explicit_resumes.insert(task.clone());
                    }
                    reached.push(task.clone());
                }
                Step::Halt(halt) => {
                    // The run that is going is stopped by this control: it is a step of that run, and the last one.
                    let event = ActivityEvent::Control {
                        action: steer.into(),
                        by: client.clone(),
                    };
                    self.record_control_step(task, now, &event);
                    self.stop_causes.insert(task.clone(), StopCause::Human);
                    self.halt(task, halt);
                    halted.push(task.clone());
                    reached.push(task.clone());
                }
                Step::Skip(why) => skipped.push((task.clone(), status, why)),
            }
        }
        let kept = self.clear_stop_notices(steer, &aimed, &reached).await?;
        if reached.is_empty() {
            if kept {
                self.save().await?;
            }
            return Ok(Err(nothing_done(steer, target, &skipped)));
        }
        self.parts.state.record_activities(Timestamp::now(&self.parts.clock)?);
        self.save().await?;
        // The control is recorded before what it causes: a team stopped ends its rounds after it.
        self.record_controlled(
            now,
            steer.into(),
            target,
            aimed.first().map(|first| &first.team),
            &reached,
            (client, &decided_by),
        );
        for event in events {
            self.publish(now, event);
        }
        for Aimed { team, .. } in &aimed {
            self.publish_summary(now, team);
        }
        self.settle_halted(&halted).await?;
        for Aimed { task, team } in &aimed {
            if reached.contains(task) {
                self.after_move(task, team, steer)?;
            }
        }
        if steer == Steer::Stop {
            self.abandon_stopped_teams(&aimed).await?;
        }
        self.record_control(client, steer.into(), target, &aimed, &reached)
            .await?;
        Ok(Ok(Reply::Applied {
            tasks: reached,
            entry: None,
        }))
    }

    /// Carries out `agent stop` and returns the reply with the acknowledgement of a worker's stop, when there is one.
    ///
    /// # Errors
    /// [`OwnerError`] when the state cannot be saved.
    pub(super) async fn stop_request(
        &mut self,
        client: &Client,
        request: ControlRequest,
        decided_by: DecidedBy,
    ) -> Result<Result<(Reply, Option<String>), Failure>, OwnerError> {
        if let Target::Task(task) = &request.target
            && let Some(answer) = self.stop_worker_task(task)
        {
            return Ok(answer.map(|(reply, ack)| (reply, Some(ack))));
        }
        Ok(self
            .control_request(client, Steer::Stop, &request.target, decided_by)
            .await?
            .map(|reply| (reply, None)))
    }

    /// Stops the run of a worker's task `task` and answers with what becomes of its request; `None` when `task` is not a
    /// worker's task whose request is being served.
    fn stop_worker_task(&mut self, task: &TaskId) -> Option<Result<(Reply, String), Failure>> {
        let served = self.serving.get(task)?.clone();
        let Some(cancel) = self.cancels.get(task) else {
            return Some(Err(Failure {
                kind: FailureKind::Conflict,
                message: format!(
                    "the worker's run of request H{} of {} has not started yet: nothing was stopped",
                    served.request.number(),
                    served.requester
                ),
            }));
        };
        cancel.cancel();
        self.stop_causes.insert(task.clone(), StopCause::Human);
        self.request_stops.insert(task.clone());
        Some(Ok((
            Reply::Applied {
                tasks: vec![task.clone()],
                entry: None,
            },
            format!(
                "stopped the worker's run of request H{} of {}: the request goes to another worker or back to its requester",
                served.request.number(),
                served.requester
            ),
        )))
    }

    /// Clears the outside-round notice of the tasks a stop reached and keeps the stop in the state where the notice
    /// cannot be removed; returns whether any stop was kept there.
    async fn clear_stop_notices(
        &mut self,
        steer: Steer,
        aimed: &[Aimed],
        reached: &[TaskId],
    ) -> Result<bool, OwnerError> {
        // A stop is a lasting stop: it clears the outside-round notice, so the human's stop is never taken for the
        // harness's. The stop is already applied, so a record that cannot be removed is logged and the request answers.
        // The record is then rewritten where it lies, so that it no longer counts as a claim for any later daemon, and
        // the task is kept in the state's `lasting_stops`, which a restart of the daemon keeps, for the cases where
        // the record cannot say it (no run to name, a pending rearm, a file that cannot be written). A control that
        // moved the task ends that.
        let mut kept = false;
        for Aimed { task, .. } in aimed {
            if steer != Steer::Stop {
                if reached.contains(task) {
                    self.parts.state.clear_lasting_stop(task);
                }
                continue;
            }
            let directory = self.parts.store.home().task_dir(task);
            match notice::remove(&directory).await {
                Ok(()) => {
                    self.parts.state.clear_lasting_stop(task);
                }
                Err(error) => {
                    self.parts.state.add_lasting_stop(task.clone());
                    kept = true;
                    tracing::warn!(
                        event = LogEvent::RunOutsideRound.as_str(),
                        task = %task,
                        error = %error_chain(&error),
                        "the outside-round notice of a stopped task cannot be removed: it is rewritten in place"
                    );
                    if let Err(error) = notice::disarm(&directory).await {
                        tracing::warn!(
                            event = LogEvent::RunOutsideRound.as_str(),
                            task = %task,
                            error = %error_chain(&error),
                            "the outside-round notice of a stopped task cannot be rewritten: the task is kept stopped by its entry in the state's lasting stops"
                        );
                    }
                }
            }
        }
        Ok(kept)
    }

    /// Abandons the open rounds of the teams that a stop left with nobody to work: no task of their crew is left to run,
    /// ask, wait or be resumed by itself. A team that has a task going keeps its rounds.
    async fn abandon_stopped_teams(&mut self, aimed: &[Aimed]) -> Result<(), OwnerError> {
        let mut teams: Vec<&TeamId> = aimed.iter().map(|aimed| &aimed.team).collect();
        teams.dedup();
        let now = Timestamp::now(&self.parts.clock)?;
        for team in teams {
            if !self.parts.state.team(team).is_some_and(round_state::is_stopped) {
                continue;
            }
            let mut look = Look::default();
            self.abandon_open_rounds(team, now, &mut look)?;
            if look.changed {
                self.parts.state.record_activities(Timestamp::now(&self.parts.clock)?);
                self.save().await?;
                for event in look.events {
                    self.publish(now, event);
                }
                self.publish_summary(now, team);
            }
        }
        Ok(())
    }

    /// The tasks of `target`: a task, or the tasks `reach` says of a team.
    fn aim(&self, target: &Target, reach: Reach) -> Result<Vec<Aimed>, Failure> {
        match target {
            Target::Task(task) => {
                let found = self
                    .parts
                    .state
                    .find_task(task)
                    .ok_or_else(|| self.no_such_task(task))?;
                Ok(vec![Aimed {
                    task: task.clone(),
                    team: found.team.id().clone(),
                }])
            }
            Target::Team(team) => {
                let found = self.parts.state.team(team).ok_or_else(|| Failure {
                    kind: FailureKind::NotFound,
                    message: format!("there is no team {team}"),
                })?;
                let crew = found.crew().roster().into_iter().map(|(_, member)| member);
                let tasks: Vec<TaskId> = match reach {
                    Reach::CrewAndReviewers => crew
                        .filter(|member| !member.released_to_lead() && !member.given_to_lead())
                        .chain(found.reviewers().iter().filter(|member| {
                            crate::daemon::merge::review_asked(found, member.task())
                                || matches!(member.status(), TaskStatus::Running | TaskStatus::Queued)
                        }))
                        .map(|member| member.task().clone())
                        .collect(),
                    Reach::Crew => crew.map(|member| member.task().clone()).collect(),
                };
                Ok(tasks
                    .into_iter()
                    .map(|task| Aimed {
                        task,
                        team: team.clone(),
                    })
                    .collect())
            }
            Target::Round(round) => Err(Failure {
                kind: FailureKind::Invalid,
                message: format!("{round} is a round, which is not controlled: use its team or one of its tasks"),
            }),
        }
    }

    /// The status of `task`.
    pub(super) fn status_of(&self, task: &TaskId) -> Result<TaskStatus, OwnerError> {
        self.parts
            .state
            .find_task(task)
            .map(|found| found.member.status())
            .ok_or_else(|| OwnerError::LostTask { task: task.clone() })
    }

    /// Changes the status of `task`, which has no run going, to `next`.
    pub(super) fn move_task(
        &mut self,
        task: &TaskId,
        team: &TeamId,
        steer: Steer,
        next: TaskStatus,
        stop_cause: Option<StopCause>,
        events: &mut Vec<EventKind>,
    ) -> Result<(), OwnerError> {
        if steer == Steer::Stop && next == TaskStatus::Stopped {
            let cause = stop_cause.unwrap_or(StopCause::Human);
            self.move_idle(task, team, next, agent_core::state::IdleCause::Stopped(cause), events)?;
        } else {
            self.move_to(task, team, next, events)?;
        }
        // A later control supersedes a task resume that has not started yet.
        self.explicit_resumes.remove(task);
        // A gate that waits or runs for the task is the work the human stopped or paused.
        if matches!(steer, Steer::Stop | Steer::Pause) {
            self.stop_gates(task);
            // A stopped or paused task is not resumed with the order of a cut.
            self.drop_commit_order(task);
            self.overdue_cuts.remove(task);
        }
        // What waited for a time or for a hang count that no longer applies: the human decided.
        self.wakes.remove(task);
        self.hangs.remove(task);
        // A pause is the human's own from here on, whatever refusal the last run of the task ended with; any other control
        // moves the task out of it.
        if steer == Steer::Pause {
            let at = self.pause_moment(task);
            self.human_pauses.insert(task.clone(), at);
        } else {
            self.human_pauses.remove(task);
        }
        // A stopped task starts again with the whole task, not with a reason it was given before it was stopped.
        if steer == Steer::Stop {
            self.reasons.remove(task);
        }
        // A team that was finished and is resumed has work again, and is looked at again.
        if steer == Steer::Resume {
            self.closed.remove(team);
            self.watch.reset_item_blocked_for_task(&self.parts.state, team, task);
        }
        Ok(())
    }

    /// What follows a task that changed its status without a run: its team is looked at, and a request a worker was to serve
    /// is answered when the worker is stopped.
    pub(super) fn after_move(&mut self, task: &TaskId, team: &TeamId, steer: Steer) -> Result<(), OwnerError> {
        if steer == Steer::Stop {
            let located = self.locate(task)?;
            self.after_run(task, &located, &RunEnd::Stopped, None)?;
        }
        self.look_at(team);
        Ok(())
    }

    /// Has the run of `task` stopped; the end of the run sets the status of the task.
    pub(super) fn halt(&mut self, task: &TaskId, halt: Halt) {
        self.request_stops.remove(task);
        self.halts.insert(task.clone(), halt);
        self.stop_gates(task);
        if let Some(cancel) = self.cancels.get(task) {
            cancel.cancel();
        }
    }

    /// Waits until the runs of `halted` have ended and their tasks are recorded.
    ///
    /// The runs of other tasks that end meanwhile are recorded as they come.
    pub(super) async fn settle_halted(&mut self, halted: &[TaskId]) -> Result<(), OwnerError> {
        while halted.iter().any(|task| self.in_flight.contains(task)) {
            let Some(joined) = self.runs.join_next_with_id().await else {
                break;
            };
            self.settle_joined(joined).await?;
        }
        for task in halted {
            if self.parked.contains_key(task) {
                self.halt_parked_check(task).await?;
            }
        }
        // A halt whose run was gone already is not left for the next run of the task.
        for task in halted {
            self.halts.remove(task);
            self.stop_causes.remove(task);
        }
        Ok(())
    }

    /// Hands the history a control of the human: what it was, what it was aimed at, who used it and the tasks it reached.
    fn record_controlled(
        &self,
        at: Timestamp,
        action: ControlAction,
        target: &Target,
        team: Option<&TeamId>,
        reached: &[TaskId],
        (client, decided_by): (&Client, &DecidedBy),
    ) {
        let Some(team) = team else {
            return;
        };
        self.record_event_at(
            at,
            team,
            self.rounds_of_tasks(reached),
            HistoryEvent::Controlled {
                action,
                target: target.clone(),
                by: client.clone(),
                tasks: reached.to_vec(),
                decided_by: super::history::recorded_decider(decided_by),
            },
        );
    }

    /// Records a control of the human: its event, once for the target, and a line in the activity log of each task it
    /// reached.
    ///
    /// # Errors
    /// [`OwnerError`] when the clock cannot give a timestamp for those records.
    fn record_control(
        &mut self,
        client: &Client,
        action: ControlAction,
        target: &Target,
        aimed: &[Aimed],
        reached: &[TaskId],
    ) -> std::future::Ready<Result<(), OwnerError>> {
        // Keep the control API awaitable while recording itself only queues history writes.
        std::future::ready((|| {
            let now = Timestamp::now(&self.parts.clock)?;
            let Some(first) = aimed.first() else {
                return Ok(());
            };
            // A round is refused before a control is recorded: `aim` has no task for it.
            let task = match target {
                Target::Task(task) => Some(task.clone()),
                Target::Team(_) | Target::Round(_) => None,
            };
            self.publish(
                now,
                EventKind::Controlled {
                    team: first.team.clone(),
                    task,
                    action,
                    by: client.clone(),
                },
            );
            for task in reached {
                let event = ActivityEvent::Control {
                    action,
                    by: client.clone(),
                };
                self.record_control_step(task, now, &event);
            }
            tracing::info!(
                event = LogEvent::ControlUsed.as_str(),
                action = ?action,
                tasks = reached.len(),
                "the human used a control"
            );
            Ok(())
        })())
    }

    // ---- renew ----------------------------------------------------------------------------------------------

    /// Starts the next run of a task as a new session, briefed from its checkpoint, its commits and its unread messages:
    /// the task is refused unless it can be resumed and has a session to renew, then the session begins and the task is
    /// resumed as `agent resume` resumes it.
    ///
    /// # Errors
    /// [`OwnerError`] when the state cannot be saved or the clock gives no time.
    pub(super) async fn renew_request(
        &mut self,
        client: &Client,
        request: ControlRequest,
        decided_by: DecidedBy,
    ) -> Result<Result<Reply, Failure>, OwnerError> {
        let ControlRequest { target } = request;
        let task = match &target {
            Target::Task(task) => task.clone(),
            Target::Team(team) => {
                return Ok(Err(not_a_task(&format!("{team} is a team"))));
            }
            Target::Round(round) => {
                return Ok(Err(not_a_task(&format!("{round} is a round"))));
            }
        };
        let aimed = match self.aim(&target, Reach::CrewAndReviewers) {
            Ok(aimed) => aimed,
            Err(failure) => return Ok(Err(failure)),
        };
        if let Some(failure) = self.renew_refusal(&task, &target)? {
            return Ok(Err(failure));
        }
        let now = Timestamp::now(&self.parts.clock)?;
        if !self.parts.state.begin_human_session(&task, now)? {
            return Ok(Err(renew_conflict(no_session_to_renew(&task))));
        }
        self.queue_for_task(&task, CheckpointCause::HolderChanged);
        self.parts.state.record_activities(Timestamp::now(&self.parts.clock)?);
        self.save().await?;
        self.record_controlled(
            now,
            ControlAction::Renew,
            &target,
            aimed.first().map(|first| &first.team),
            std::slice::from_ref(&task),
            (client, &decided_by),
        );
        self.record_control(
            client,
            ControlAction::Renew,
            &target,
            &aimed,
            std::slice::from_ref(&task),
        )
        .await?;
        self.resume_request(client, &target, decided_by).await
    }

    /// Why `task` cannot be renewed now, if it cannot: a run going, the task done, a worker or a reviewer, no run yet, or
    /// a status that `agent resume` would refuse as well. Nothing is changed.
    fn renew_refusal(&self, task: &TaskId, target: &Target) -> Result<Option<Failure>, OwnerError> {
        let found = self
            .parts
            .state
            .find_task(task)
            .ok_or_else(|| OwnerError::LostTask { task: task.clone() })?;
        let status = found.member.status();
        let role = found.role;
        let message = match status {
            TaskStatus::Running => Some(format!("{task} is running: stop it first with `agent stop {task}`")),
            TaskStatus::Done => Some(format!("{task} is done: nothing is left to do for it")),
            TaskStatus::Queued
            | TaskStatus::Waiting
            | TaskStatus::Questions
            | TaskStatus::Paused
            | TaskStatus::Stopped
            | TaskStatus::Failed => match role {
                Role::Worker | Role::Reviewer | Role::Investigator | Role::Security => {
                    Some(format!("{task} is a {role}: only a lead or a member can be renewed"))
                }
                Role::Solo | Role::Coordinator | Role::Member if found.member.runs().is_empty() => {
                    Some(no_session_to_renew(task))
                }
                Role::Solo | Role::Coordinator | Role::Member => None,
            },
        };
        if let Some(message) = message {
            return Ok(Some(renew_conflict(message)));
        }
        // The task is resumed after its session begins: a status that a resume leaves alone is refused before anything
        // is recorded, with the words of the resume.
        Ok(match decide(Steer::Resume, status) {
            Step::Skip(why) => Some(nothing_done(Steer::Resume, target, &[(task.clone(), status, why)])),
            Step::Move(_) | Step::Halt(_) => None,
        })
    }

    /// What `agent resume` does for `target`: the steps of its team that wait for GitHub or git are tried again, and when
    /// none did, its tasks are started again.
    ///
    /// # Errors
    /// [`OwnerError`] when the state cannot be saved.
    pub(super) async fn resume_request(
        &mut self,
        client: &Client,
        target: &Target,
        decided_by: DecidedBy,
    ) -> Result<Result<Reply, Failure>, OwnerError> {
        if self.resume_waits(target) > 0 {
            // The resume is for the steps that waited: they are tried at the next look, and no task of the team is
            // started again for it.
            return Ok(Ok(Reply::Applied {
                tasks: Vec::new(),
                entry: None,
            }));
        }
        let reply = self.control_request(client, Steer::Resume, target, decided_by).await?;
        let Ok(Reply::Applied { tasks, entry: None }) = &reply else {
            return Ok(reply);
        };
        let tasks = tasks.clone();
        // The rounds of the items the resumed tasks work on, per team: the other stopped items stay stopped.
        let mut scopes: Vec<(TeamId, Vec<ItemId>)> = Vec::new();
        for task in &tasks {
            let found = self
                .parts
                .state
                .find_task(task)
                .ok_or_else(|| OwnerError::LostTask { task: task.clone() })?;
            let items = found.team.resume_scope(found.member.agent().name());
            match scopes.iter_mut().find(|(team, _)| team == found.team.id()) {
                Some((_, scope)) => scope.extend(items),
                None => scopes.push((found.team.id().clone(), items)),
            }
        }
        let now = Timestamp::now(&self.parts.clock)?;
        for (team, items) in scopes {
            let mut look = Look::default();
            // The resume is already applied: a refused reopening is logged, and the reply stays `Applied`. Rounds reopened
            // before the failure are kept and saved below.
            if let Err(error) = self.reopen_abandoned_rounds(&team, &items, now, &mut look) {
                tracing::warn!(
                    event = LogEvent::RoundChanged.as_str(),
                    team = %team,
                    change = "reopen_failed",
                    error = %error_chain(&error),
                    "an abandoned round could not be reopened after a resume"
                );
            }
            if look.changed {
                self.parts.state.record_activities(Timestamp::now(&self.parts.clock)?);
                self.save().await?;
                for event in look.events {
                    self.publish(now, event);
                }
                self.publish_summary(now, &team);
            }
        }
        let outside = self.stop_resumed_outside_rounds(&tasks).await?;
        if outside.is_empty() {
            return Ok(reply);
        }
        Ok(Ok(Reply::ResumedOutsideRound { tasks, outside }))
    }

    // ---- say ------------------------------------------------------------------------------------------------

    /// Puts what the human says on the bus, for the agent of the task or for the team.
    ///
    /// # Errors
    /// [`OwnerError`] when the state cannot be saved or a name is not an agent name.
    pub(super) async fn say_request(
        &mut self,
        client: &Client,
        request: SayRequest,
        decided_by: DecidedBy,
    ) -> Result<Result<Reply, Failure>, OwnerError> {
        let SayRequest { target, text } = request;
        let aimed = match self.aim(&target, Reach::Crew) {
            Ok(aimed) => aimed,
            Err(failure) => return Ok(Err(failure)),
        };
        let mut hearing = Vec::new();
        for Aimed { task, .. } in &aimed {
            if self.status_of(task)? != TaskStatus::Done {
                hearing.push(task.clone());
            }
        }
        if hearing.is_empty() {
            return Ok(Err(Failure {
                kind: FailureKind::Conflict,
                message: format!("nobody is left to hear it: {} is done", describe(&target)),
            }));
        }
        let recipients = self.recipients(&target, &hearing)?;
        let from: AgentName = HUMAN.parse()?;
        let message = Outgoing::Chat {
            text: text.as_str().to_owned(),
        };
        for recipient in &recipients {
            if let Err(error) = self.parts.bus.send(&from, recipient, &message).await {
                tracing::warn!(
                    event = LogEvent::BusDown.as_str(),
                    error = %error_chain(&error),
                    "cannot put a message on the agentbus"
                );
                return Ok(Err(Failure {
                    kind: FailureKind::Internal,
                    message: format!("cannot put the message on the agentbus: {}", error_chain(&error)),
                }));
            }
        }
        if let Some(first) = aimed.first() {
            self.record_event(
                &first.team,
                self.rounds_of_tasks(&hearing),
                HistoryEvent::Controlled {
                    action: ControlAction::Say,
                    target: target.clone(),
                    by: client.clone(),
                    tasks: hearing.clone(),
                    decided_by: super::history::recorded_decider(&decided_by),
                },
            );
        }
        self.record_control(client, ControlAction::Say, &target, &aimed, &hearing)
            .await?;
        let mut look = Look::default();
        let mut cleared = Vec::new();
        for task in &hearing {
            if self.parts.state.escalations().is_held(task) {
                let status = self.status_of(task)?;
                self.parts.state.escalations_mut().clear_gate(task);
                if status == TaskStatus::Waiting {
                    // A human answer releases the hold directly, including while a fix response is retained.
                    self.release(task, Why::Woken, &mut look)?;
                }
                cleared.push(task);
            }
        }
        if !cleared.is_empty() {
            self.parts.state.record_activities(Timestamp::now(&self.parts.clock)?);
            self.save().await?;
            let now = Timestamp::now(&self.parts.clock)?;
            for event in look.events {
                self.publish(now, event);
            }
            for task in cleared {
                tracing::debug!(event = LogEvent::DecisionTaken.as_str(), decision = "gate_hold",
                    %task, input = %task, result = "cleared: the human said something to the lead",
                    "the human message ends the lead's gate hold");
            }
        }
        for task in &hearing {
            self.note_message_to(task);
        }
        for Aimed { team, .. } in &aimed {
            // A member asleep is woken by the message, which the look at its team finds.
            self.look_at(team);
        }
        Ok(Ok(Reply::Applied {
            tasks: hearing,
            entry: None,
        }))
    }

    /// Who the bus is told to deliver to: the agent of a task; for a team, the team when it has one on the bus, else each
    /// of its agents.
    fn recipients(&self, target: &Target, hearing: &[TaskId]) -> Result<Vec<Recipient>, OwnerError> {
        match target {
            Target::Task(task) => Ok(vec![self.recipient_of(task)?]),
            // Nobody hears a round: `aim` refused it before.
            Target::Round(_) => Ok(Vec::new()),
            Target::Team(team) => {
                let on_bus = self
                    .parts
                    .state
                    .team(team)
                    .is_some_and(|found| found.crew().coordinator().is_some());
                if on_bus {
                    return Ok(vec![Recipient::Team(team.clone())]);
                }
                hearing.iter().map(|task| self.recipient_of(task)).collect()
            }
        }
    }

    /// Who a word to `task` is for: its agent in the team when the task is a crew task of a team on the bus, else in
    /// the task itself (a solo task, reviewer or investigator) — an agent in several teams has a session in each, while a
    /// reviewer or investigator is not a bus member of the team and is addressed by its task.
    pub(super) fn recipient_of(&self, task: &TaskId) -> Result<Recipient, OwnerError> {
        let agent = self.agent_of(task)?;
        let team = self
            .parts
            .state
            .find_task(task)
            .filter(|found| {
                let is_crew = match found.role {
                    Role::Solo | Role::Coordinator | Role::Member | Role::Worker => true,
                    Role::Reviewer | Role::Investigator | Role::Security => false,
                };
                is_crew && found.team.crew().coordinator().is_some()
            })
            .map(|found| found.team.id().clone());
        Ok(match team {
            Some(team) => Recipient::Member { agent, team },
            None => Recipient::Task {
                agent,
                task: task.clone(),
            },
        })
    }

    /// The agent of `task`.
    fn agent_of(&self, task: &TaskId) -> Result<AgentName, OwnerError> {
        let found = self
            .parts
            .state
            .find_task(task)
            .ok_or_else(|| OwnerError::LostTask { task: task.clone() })?;
        Ok(found.member.agent().name().parse()?)
    }
}

/// What a target is called in a message: the task or the team.
fn describe(target: &Target) -> String {
    match target {
        Target::Task(task) => format!("task {task}"),
        Target::Team(team) => format!("every task of team {team}"),
        Target::Round(round) => format!("round {round}"),
    }
}

/// The refusal of a renewal aimed at something else than a task: `what` says what it was aimed at.
fn not_a_task(what: &str) -> Failure {
    Failure {
        kind: FailureKind::Invalid,
        message: format!("{what}: `agent renew` takes one task (`task-…`)"),
    }
}

/// The words of the refusal of a renewal of a task that never ran: the one source for the check before the session
/// begins and for the case where beginning it finds no run.
fn no_session_to_renew(task: &TaskId) -> String {
    format!("{task} has no run yet: there is no session to renew")
}

/// The refusal of a renewal: the task is in a state that cannot be renewed.
fn renew_conflict(message: String) -> Failure {
    Failure {
        kind: FailureKind::Conflict,
        message,
    }
}

/// The refusal of a control that did nothing to any task of `target`: why, for each task.
fn nothing_done(steer: Steer, target: &Target, skipped: &[(TaskId, TaskStatus, Skipped)]) -> Failure {
    let message = match (target, skipped) {
        (Target::Task(task), [(_, status, why)]) => format!("task {task} is {status}: {}", why.because(steer)),
        (Target::Task(_) | Target::Team(_) | Target::Round(_), _) => {
            let lines: Vec<String> = skipped
                .iter()
                .map(|(task, status, why)| format!("- task {task} is {status}: {}", why.because(steer)))
                .collect();
            format!(
                "{} does nothing to {}:\n{}",
                <&'static str>::from(ControlAction::from(steer)),
                describe(target),
                lines.join("\n")
            )
        }
    };
    Failure {
        kind: FailureKind::Conflict,
        message,
    }
}

impl Owner {
    // ---- notify -----------------------------------------------------------------------

    /// Files a supervisor's or the human's `notify` as a notification for the human, with its sender on the
    /// body's first line, and runs the notification command on it.
    ///
    /// # Errors
    /// [`OwnerError`] when the notification cannot be queued or the clock fails.
    pub(super) fn notify_command(
        &mut self,
        request: agent_core::protocol::NotifyRequest,
        decided_by: DecidedBy,
    ) -> Result<Result<Reply, Failure>, OwnerError> {
        let agent_core::protocol::NotifyRequest { title, text } = request;
        let (from, supervisor) = match decided_by {
            DecidedBy::Supervisor { name } => (format!("supervisor {name}"), Some(name)),
            DecidedBy::Human => ("the human".to_owned(), None),
            DecidedBy::Run { task } => (format!("the run of task {task}"), None),
        };
        // The bounds are the ones `agent hostctl notify` checks: a title of at most 120 characters, 8 KiB of text.
        let notification = match agent_core::hostctl::check_notification(&title, &text)
            .map_err(|error| error.to_string())
            .and_then(|()| {
                agent_runtime::notify::Notification::new(title.trim(), &format!("From: {from}\n\n{text}\n"))
                    .map_err(|error| error.to_string())
            }) {
            Ok(notification) => notification,
            Err(error) => {
                return Ok(Err(Failure {
                    kind: FailureKind::Invalid,
                    message: format!("the notification cannot be made: {error}"),
                }));
            }
        };
        if let Some(name) = supervisor {
            // A supervisor's notice keeps the daemon's own task notifications room in the queue, as it keeps
            // `agent hostctl notify`'s hourly bound.
            if self.parts.notices.capacity() <= crate::daemon::notifier::SUPERVISOR_RESERVED {
                return Ok(Err(Failure {
                    kind: FailureKind::Refused,
                    message: "refused: the notification queue is full; ask again later".to_owned(),
                }));
            }
            let limit = self
                .supervisor_notices
                .by_name
                .entry(name)
                .or_insert_with(|| agent_core::hostctl::RateLimit::new(NOTIFY_PER_HOUR, HOUR));
            if !limit.admit(Instant::now()) {
                return Ok(Err(Failure {
                    kind: FailureKind::Refused,
                    message: format!(
                        "refused: {NOTIFY_PER_HOUR} notifications an hour is the most for a supervisor; ask again when the hour has passed"
                    ),
                }));
            }
        }
        let at = Timestamp::now(&self.parts.clock)?;
        let delivery = crate::daemon::notifier::Delivery {
            at,
            rounds: Vec::new(),
            subject: crate::daemon::notifier::DeliverySubject::Supervisor,
            notification,
        };
        if let Err(error) = self.parts.notices.try_send(delivery) {
            return Ok(Err(Failure {
                kind: FailureKind::Internal,
                message: format!("the notification cannot be queued: {error}"),
            }));
        }
        Ok(Ok(Reply::Notified { from }))
    }
}

#[cfg(test)]
mod renew_tests;
#[cfg(test)]
mod tests;
