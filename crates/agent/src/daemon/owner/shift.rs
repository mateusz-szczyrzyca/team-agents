//! Lead task shifts on minute ticks: rotates coordinator and solo tasks to the next free agent.

use agent_core::decide::ladder::Trouble;
use agent_core::decide::shift::{ShiftCheck, ShiftLimits, shift_target_except};
use agent_core::history::CheckpointCause;
use agent_core::ids::{AgentName, ItemId, TaskId, TeamId};
use agent_core::kinds::Role;
use agent_core::log::LogEvent;
use agent_core::protocol::EventKind;
use agent_core::state::{Choice, ItemPhase, Participant, StopCause, Timestamp};
use agent_core::status::TaskStatus;
use agent_runtime::agentbus::{AgentBusError, MemberState, Outgoing, Recipient};
use agent_runtime::history::log_decision;
use agent_runtime::process::error_chain;

use super::{Halt, Owner, OwnerError, StageAnswer, TeamPrompt, Variables};

/// Maximum time a due shift lets an accepted gate finish.
const SHIFT_GATE_GRACE: time::Duration = time::Duration::minutes(15);

/// Gate answers and shift waiting periods owned by the daemon.
#[derive(Default)]
pub(super) struct Tracking {
    /// The task that owns each outstanding gate answer.
    pub(super) gate_answer_tasks: std::collections::HashMap<tokio::task::Id, TaskId>,
    /// The recorded result of each task-requested gate answer, delivered when the answer task finishes.
    /// Absent for harness-owned gates, which the harness handles directly.
    pub(super) gate_answer_results: std::collections::HashMap<
        tokio::task::Id,
        tokio::sync::oneshot::Receiver<Option<agent_core::state::GateResult>>,
    >,
    /// The spans of each task's gate answers: from the request until the gate service released the task's files. An
    /// open span has no `answered_at`; the round clock reads the spans as waits of the human.
    pub(super) gate_spans: std::collections::HashMap<TaskId, Vec<agent_core::decide::round_limit::HumanWait>>,
    /// When waiting for a task's running gate began.
    pub(super) gate_wait_since: std::collections::HashMap<TaskId, Timestamp>,
    /// Tasks whose lack of a free agent has already been logged this shift.
    pub(super) shift_no_free_logged: std::collections::HashSet<TaskId>,
    /// The after-merge stage jobs whose answers the owner waits for, by the task of their answer.
    pub(super) stage_answers: std::collections::HashMap<tokio::task::Id, StageAnswer>,
}

impl Owner {
    /// On its minute tick, checks live lead tasks and rotates their holders when shifts are due.
    ///
    /// # Errors
    /// [`OwnerError`] when saving state fails or tasks are lost.
    pub(super) async fn check_lead_shifts(&mut self) -> Result<(), OwnerError> {
        let now = Timestamp::now(&self.parts.clock)?;
        let replacement_agents = self.parts.settings.config.replacement().agents().to_vec();
        // An agent of a paused or held account takes nothing new, so a shift never hands a task to it (#490).
        let unavailable = self.unavailable_agents_at(now);

        let candidates: Vec<(TeamId, TaskId, Role, AgentName)> = self
            .parts
            .state
            .teams()
            .iter()
            .filter(|team| !self.closed.contains(team.id()))
            .flat_map(|team| {
                team.crew()
                    .roster()
                    .into_iter()
                    .filter(|(role, lead)| {
                        matches!(role, Role::Solo | Role::Coordinator)
                            && !matches!(
                                lead.status(),
                                TaskStatus::Done | TaskStatus::Paused | TaskStatus::Stopped | TaskStatus::Failed
                            )
                    })
                    .map(|(role, lead)| (team.id().clone(), lead.task().clone(), role, lead.agent().agent_name()))
            })
            .collect();

        for (team_id, task, role, holder) in candidates {
            let Some(team) = self.parts.state.team(&team_id) else {
                continue;
            };
            let shift_minutes = self.parts.settings.config_for(team.repo()).limits().lead_shift_minutes;
            if shift_minutes == 0 {
                continue;
            }
            let limits = ShiftLimits {
                lead_shift_minutes: shift_minutes,
                now,
                replacement_agents: &replacement_agents,
            };
            let check = shift_target_except(&task, team, &self.parts.state, &limits, &unavailable);
            match check {
                ShiftCheck::NotDue => {
                    self.shift_tracking.shift_no_free_logged.remove(&task);
                    self.shift_tracking.gate_wait_since.remove(&task);
                }
                ShiftCheck::NoneFree => {
                    self.shift_tracking.gate_wait_since.remove(&task);
                    if self.shift_tracking.shift_no_free_logged.insert(task.clone()) {
                        let worked_secs = team
                            .find(&task)
                            .map_or(0, |(_, lead)| agent_core::decide::shift::worked_secs(lead, now));
                        let worked_minutes = worked_secs / 60;
                        tracing::info!(
                            event = LogEvent::ShiftNoFreeAgent.as_str(),
                            task = %task,
                            holder = holder.as_str(),
                            worked_minutes = worked_minutes,
                            "a lead task reached its shift boundary but no eligible replacement agent was free"
                        );
                    }
                }
                ShiftCheck::To(candidate) => {
                    let is_gating = self.shift_tracking.gate_answer_tasks.values().any(|t| t == &task);
                    if is_gating {
                        let wait_start = *self.shift_tracking.gate_wait_since.entry(task.clone()).or_insert(now);
                        let waiting_duration = now.as_utc() - wait_start.as_utc();
                        if waiting_duration < SHIFT_GATE_GRACE {
                            continue;
                        }
                    }
                    self.shift_tracking.shift_no_free_logged.remove(&task);
                    self.shift_tracking.gate_wait_since.remove(&task);

                    if role == Role::Solo {
                        self.execute_solo_shift(&team_id, &task, &candidate, now).await?;
                    } else {
                        self.execute_team_shift(&team_id, &task, &candidate, now).await?;
                    }
                }
            }
        }
        Ok(())
    }

    /// Hands over a solo task to the next replacement agent with reason `shift`.
    async fn execute_solo_shift(
        &mut self,
        team_id: &TeamId,
        task: &TaskId,
        candidate: &AgentName,
        now: Timestamp,
    ) -> Result<(), OwnerError> {
        // Validate the target before interrupting a run. In particular, reviewers already
        // occupy a place in a solo team even when they have no active review.
        let Some(found) = self.parts.state.find_task(task) else {
            return Ok(());
        };
        let target_in_team = found
            .team
            .crew()
            .roster()
            .into_iter()
            .map(|(_, member)| member)
            .chain(found.team.reviewers())
            .any(|member| member.agent().agent_name() == *candidate);
        if found.role != Role::Solo
            || self.closed.contains(team_id)
            || matches!(
                found.member.status(),
                TaskStatus::Done
                    | TaskStatus::Paused
                    | TaskStatus::Questions
                    | TaskStatus::Stopped
                    | TaskStatus::Failed
            )
            || target_in_team
            || self
                .participant_of(candidate)
                .is_none_or(|agent| matches!(agent, agent_core::state::Participant::Worker(_)))
        {
            tracing::warn!(task = %task, agent = %candidate, "lead shift skipped: target or task is no longer eligible");
            return Ok(());
        }
        self.stop_gates(task);
        let was_running = self.in_flight.contains(task)
            || self
                .parts
                .state
                .find_task(task)
                .is_some_and(|f| f.member.status() == TaskStatus::Running || f.member.current_run().is_some());
        if was_running {
            self.stop_causes.insert(task.clone(), StopCause::LeadShift);
            self.halt(task, Halt::Stop);
            self.settle_halted(std::slice::from_ref(task)).await?;
        }

        self.complete_solo_shift(team_id, task, candidate, now, was_running)
            .await
    }

    /// Completes a solo shift after interruption, recovering if eligibility changed while settling.
    async fn complete_solo_shift(
        &mut self,
        team_id: &TeamId,
        task: &TaskId,
        candidate: &AgentName,
        now: Timestamp,
        was_running: bool,
    ) -> Result<(), OwnerError> {
        let (held, status) = {
            let found = self
                .parts
                .state
                .find_task(task)
                .ok_or_else(|| OwnerError::LostTask { task: task.clone() })?;
            (found.member.agent().clone(), found.member.status())
        };

        if matches!(status, TaskStatus::Done | TaskStatus::Paused | TaskStatus::Questions)
            || self.closed.contains(team_id)
        {
            return self
                .resume_aborted_shift(team_id, std::slice::from_ref(task), now)
                .await;
        }

        if let Err(error) = self.hand_task_over(task, candidate, &held, Choice::Human, Trouble::Shift, now) {
            if !matches!(error, OwnerError::HandOver { .. }) {
                return Err(error);
            }
            tracing::warn!(task = %task, agent = %candidate, error = %error_chain(&error), "lead shift refused; retaining the current holder");
            return self
                .resume_aborted_shift(team_id, std::slice::from_ref(task), now)
                .await;
        }

        let mut events: Vec<EventKind> = Vec::new();
        if was_running && status == TaskStatus::Stopped {
            self.move_to(task, team_id, TaskStatus::Queued, &mut events)?;
        }

        log_decision(
            "shift",
            &format!("task={task}, from={}", held.name()),
            &format!("agent={candidate}"),
        );
        super::takeover::handed_over(team_id, task, held.name(), candidate.as_str(), Trouble::Shift);

        self.save().await?;
        for event in events {
            self.publish(now, event);
        }
        self.publish_summary(now, team_id);
        self.look_at(team_id);
        Ok(())
    }

    /// Checks the complete trade before either task can be interrupted.
    fn team_shift_target(
        &self,
        team_id: &TeamId,
        coord_task: &TaskId,
        candidate: &AgentName,
    ) -> Result<Option<(TaskId, Participant)>, OwnerError> {
        if self.closed.contains(team_id) {
            return Ok(None);
        }
        let target = {
            let team = self
                .parts
                .state
                .team(team_id)
                .ok_or_else(|| OwnerError::LostTeam { team: team_id.clone() })?;
            let Some(coord) = team.crew().coordinator() else {
                return Ok(None);
            };
            let Some((_, member)) = team
                .crew()
                .roster()
                .into_iter()
                .find(|(role, m)| *role == Role::Member && m.agent().agent_name() == *candidate)
            else {
                return Ok(None);
            };
            if coord.task() != coord_task
                || matches!(
                    coord.status(),
                    TaskStatus::Done
                        | TaskStatus::Paused
                        | TaskStatus::Questions
                        | TaskStatus::Stopped
                        | TaskStatus::Failed
                )
                || matches!(
                    member.status(),
                    TaskStatus::Paused | TaskStatus::Questions | TaskStatus::Stopped | TaskStatus::Failed
                )
                || member.current_run().is_some()
            {
                return Ok(None);
            }
            (member.task().clone(), member.agent().clone())
        };

        Ok(Some(target))
    }

    /// Trades the coordinator task and a member task, notifying the team on the bus.
    async fn execute_team_shift(
        &mut self,
        team_id: &TeamId,
        coord_task: &TaskId,
        candidate: &AgentName,
        now: Timestamp,
    ) -> Result<(), OwnerError> {
        let Some((member_task, agent_b)) = self.team_shift_target(team_id, coord_task, candidate)? else {
            return Ok(());
        };

        let tasks_to_halt: Vec<TaskId> =
            [coord_task.clone(), member_task.clone()]
                .into_iter()
                .filter(|t| {
                    self.in_flight.contains(t)
                        || self.parts.state.find_task(t).is_some_and(|f| {
                            f.member.status() == TaskStatus::Running || f.member.current_run().is_some()
                        })
                })
                .collect();
        self.stop_gates(coord_task);
        self.stop_gates(&member_task);
        for t in &tasks_to_halt {
            self.stop_causes.insert(t.clone(), StopCause::LeadShift);
            self.halt(t, Halt::Stop);
        }
        if !tasks_to_halt.is_empty() {
            self.settle_halted(&tasks_to_halt).await?;
        }

        let (agent_a, status_coord, status_member) = {
            let team = self
                .parts
                .state
                .team(team_id)
                .ok_or_else(|| OwnerError::LostTeam { team: team_id.clone() })?;
            let (_, coord) = team
                .crew()
                .coordinator()
                .map(|c| (Role::Coordinator, c))
                .ok_or_else(|| OwnerError::LostTask {
                    task: coord_task.clone(),
                })?;
            let (_, member) = team
                .crew()
                .roster()
                .into_iter()
                .find(|(_, m)| m.task() == &member_task)
                .ok_or_else(|| OwnerError::LostTask {
                    task: member_task.clone(),
                })?;
            (coord.agent().clone(), coord.status(), member.status())
        };

        if matches!(
            status_coord,
            TaskStatus::Done | TaskStatus::Paused | TaskStatus::Questions
        ) || matches!(status_member, TaskStatus::Paused | TaskStatus::Questions)
            || self.closed.contains(team_id)
        {
            return self.resume_aborted_shift(team_id, &tasks_to_halt, now).await;
        }

        if let Err(error) = self.trade_shift_tasks(team_id, coord_task, &member_task, &agent_a, &agent_b, now) {
            if !matches!(error, OwnerError::HandOver { .. }) {
                return Err(error);
            }
            tracing::warn!(task = %coord_task, agent = %candidate, error = %error_chain(&error), "lead trade refused; retaining the current holders");
            return self.resume_aborted_shift(team_id, &tasks_to_halt, now).await;
        }

        self.parts.state.begin_holder_session(coord_task, Trouble::Shift, now)?;
        self.parts
            .state
            .begin_holder_session(&member_task, Trouble::Shift, now)?;

        self.queue_for_task(coord_task, CheckpointCause::HolderChanged);
        self.queue_for_task(&member_task, CheckpointCause::HolderChanged);

        let mut events: Vec<EventKind> = Vec::new();
        if tasks_to_halt.contains(coord_task) && status_coord == TaskStatus::Stopped {
            self.move_to(coord_task, team_id, TaskStatus::Queued, &mut events)?;
        }
        if tasks_to_halt.contains(&member_task) && status_member == TaskStatus::Stopped {
            self.move_to(&member_task, team_id, TaskStatus::Queued, &mut events)?;
        }

        log_decision(
            "shift",
            &format!("task={coord_task}, from={}", agent_a.name()),
            &format!("agent={}", agent_b.name()),
        );
        log_decision(
            "shift",
            &format!("task={member_task}, from={}", agent_b.name()),
            &format!("agent={}", agent_a.name()),
        );
        super::takeover::handed_over(team_id, coord_task, agent_a.name(), agent_b.name(), Trouble::Shift);
        super::takeover::handed_over(team_id, &member_task, agent_b.name(), agent_a.name(), Trouble::Shift);

        self.sync_shift_bus(team_id).await?;

        self.save().await?;
        for event in events {
            self.publish(now, event);
        }
        self.publish_summary(now, team_id);
        self.look_at(team_id);
        Ok(())
    }

    /// A refused shift must not strand a run it interrupted. Human pauses and closed teams stay inactive.
    async fn resume_aborted_shift(
        &mut self,
        team_id: &TeamId,
        halted: &[TaskId],
        now: Timestamp,
    ) -> Result<(), OwnerError> {
        if self.closed.contains(team_id) {
            return Ok(());
        }
        let mut events = Vec::new();
        for task in halted {
            if self
                .parts
                .state
                .find_task(task)
                .is_some_and(|found| found.member.status() == TaskStatus::Stopped)
            {
                self.move_to(task, team_id, TaskStatus::Queued, &mut events)?;
            }
        }
        self.save().await?;
        for event in events {
            self.publish(now, event);
        }
        self.publish_summary(now, team_id);
        self.look_at(team_id);
        Ok(())
    }

    /// Captures active items before a holder changes, retaining each task's branch.
    pub(super) fn handover_items(
        &self,
        team_id: &TeamId,
        held: &Participant,
    ) -> Vec<(ItemId, agent_core::ids::BranchName)> {
        self.parts
            .state
            .team(team_id)
            .map(|team| {
                team.items()
                    .iter()
                    .filter_map(|progress| match progress.phase() {
                        ItemPhase::InProgress { assignee, branch } | ItemPhase::Fixing { assignee, branch, .. } => {
                            (assignee.as_str() == held.name()).then(|| (progress.id(), branch.clone()))
                        }
                        // An item nobody works on, or one under review or finished, is not the task's to carry.
                        ItemPhase::Pending
                        | ItemPhase::InReview { .. }
                        | ItemPhase::Approved { .. }
                        | ItemPhase::Done { .. } => None,
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Trades holders and moves each active item to its task's new holder.
    fn trade_shift_tasks(
        &mut self,
        team_id: &TeamId,
        coord_task: &TaskId,
        member_task: &TaskId,
        agent_a: &agent_core::state::Participant,
        agent_b: &agent_core::state::Participant,
        now: Timestamp,
    ) -> Result<(), OwnerError> {
        let items_a = self.handover_items(team_id, agent_a);
        let items_b = self.handover_items(team_id, agent_b);

        self.parts
            .state
            .trade_team_tasks(team_id, coord_task, member_task, now)
            .map_err(|source| OwnerError::HandOver {
                task: coord_task.clone(),
                source,
            })?;

        self.reassign_handover_items(team_id, coord_task, &agent_b.agent_name(), items_a)?;
        self.reassign_handover_items(team_id, member_task, &agent_a.agent_name(), items_b)?;

        Ok(())
    }

    /// Reconciles a shifted coordinator after a trade, retrying from durable holder state after bus failures.
    pub(super) async fn sync_shift_bus(&mut self, team_id: &TeamId) -> Result<(), OwnerError> {
        let Some(team) = self.parts.state.team(team_id) else {
            return Ok(());
        };
        let Some(lead) = team.crew().coordinator() else {
            return Ok(());
        };
        if !lead
            .renewals()
            .is_some_and(|renewal| renewal.reason() == Trouble::Shift)
        {
            return Ok(());
        }
        let candidate = lead.agent().agent_name();
        let Some(previous) = lead.past_holders().last().map(|held| held.agent.agent_name()) else {
            return Ok(());
        };
        let Some((_, member)) = team
            .crew()
            .roster()
            .into_iter()
            .find(|(_, member)| member.agent().agent_name() == previous)
        else {
            return Ok(());
        };
        let values = Variables::new()
            .with("new_holder", candidate.to_string())?
            .with("coordinator_task", lead.task().to_string())?
            .with("old_holder", previous.to_string())?
            .with("member_task", member.task().to_string())?;
        let announcement = self.parts.team_texts.render(TeamPrompt::CoordinationShift, &values)?;
        let waiting: Vec<TaskId> = team
            .crew()
            .roster()
            .into_iter()
            .filter(|(_, member)| member.status() == TaskStatus::Waiting)
            .map(|(_, member)| member.task().clone())
            .collect();
        let sender: AgentName = super::teams::BUS_SENDER.parse()?;
        let result: Result<(), AgentBusError> = async {
            self.trade_bus_records(team_id).await?;
            let on_bus = self.parts.bus.team_get(team_id).await?;
            if on_bus.lead.as_ref() == Some(&candidate) {
                return Ok(());
            }
            // The old run has ended. Mark it out before claim_lead, which deliberately refuses an active lead.
            if let Some(old) = on_bus.lead {
                self.parts.bus.team_set(team_id, &old, MemberState::Stopped).await?;
            }
            self.parts.bus.claim_lead(team_id, &candidate).await?;
            let sent = self
                .parts
                .bus
                .send(
                    &sender,
                    &Recipient::Team(team_id.clone()),
                    &Outgoing::Chat { text: announcement },
                )
                .await?;
            for task in waiting {
                self.hold_shift_notice(&task, sent.id);
            }
            Ok(())
        }
        .await;
        if let Err(error) = result {
            tracing::warn!(event = LogEvent::BusDown.as_str(), team = %team_id, error = %error_chain(&error),
                "cannot reconcile shifted coordinator on bus; the next look retries it");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
pub(crate) mod bus_tests;
