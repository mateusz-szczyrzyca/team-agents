//! `Owner::swap_request`: changes the agent holding a task on the human's word.

use agent_core::cli::ActivityEvent;
use agent_core::decide::control::DecidedBy;
use agent_core::decide::ladder::Trouble;
use agent_core::history::HistoryEvent;
use agent_core::ids::{AgentName, TaskId, TeamId};
use agent_core::kinds::Role;
use agent_core::protocol::{Client, ControlAction, Failure, Reply, SwapRefusal, SwapRequest, Target};
use agent_core::state::{Choice, StopCause, Timestamp};
use agent_core::status::TaskStatus;
use agent_runtime::history::log_decision;

use super::{Owner, OwnerError};
use crate::daemon::control::Halt;

impl Owner {
    /// The task of `agent` that has a run going in any team, if there is one: a run in progress, a current run, or a
    /// run the daemon has in flight. `agent swap` and `agent add` refuse an agent that has one.
    pub(super) fn running_task_of(&self, agent: &AgentName) -> Option<TaskId> {
        self.parts
            .state
            .teams()
            .iter()
            .flat_map(|team| {
                let crew = team.crew().roster().into_iter().map(|(_, m)| m);
                crew.chain(team.reviewers())
            })
            .find(|m| {
                m.agent().name() == agent.as_str()
                    && (m.status() == TaskStatus::Running
                        || m.current_run().is_some()
                        || self.in_flight.contains(m.task()))
            })
            .map(|m| m.task().clone())
    }

    /// Validates a swap request against configuration and current state, returning the task's
    /// [`TeamId`] on success or the refusal [`Failure`].
    fn check_swap_refusal(&self, request: &SwapRequest) -> Result<TeamId, Failure> {
        // 1. Check target agent: unknown or worker.
        if self.tier_of(&request.agent).is_none() {
            return Err(SwapRefusal::UnknownAgent {
                agent: request.agent.clone(),
            }
            .into());
        }
        if self.tier_of(&request.agent) == Some(agent_core::kinds::Tier::Worker) {
            return Err(SwapRefusal::Worker {
                agent: request.agent.clone(),
            }
            .into());
        }

        // 2. Check the task in state.
        let Some(found) = self.parts.state.find_task(&request.task) else {
            return Err(self.no_such_task(&request.task));
        };

        let team_id = found.team.id().clone();

        // Role check: only solo, coordinator or member.
        match found.role {
            Role::Solo | Role::Coordinator | Role::Member => {}
            Role::Worker | Role::Reviewer | Role::Investigator | Role::Security => {
                return Err(SwapRefusal::Role {
                    task: request.task.clone(),
                    role: found.role,
                }
                .into());
            }
        }

        // Closed team or task done.
        if self.closed.contains(&team_id) || found.member.status() == TaskStatus::Done {
            return Err(SwapRefusal::Done {
                task: request.task.clone(),
            }
            .into());
        }

        // Already held by this agent.
        if found.member.agent().name() == request.agent.as_str() {
            return Err(SwapRefusal::SameHolder {
                task: request.task.clone(),
                agent: request.agent.clone(),
            }
            .into());
        }

        // In same team.
        let in_team = found
            .team
            .crew()
            .roster()
            .into_iter()
            .map(|(_, m)| m)
            .chain(found.team.reviewers())
            .find(|m| m.agent().name() == request.agent.as_str())
            .map(|m| m.task().clone());
        if let Some(task) = in_team {
            return Err(SwapRefusal::InTeam {
                agent: request.agent.clone(),
                team: team_id,
                task,
            }
            .into());
        }

        // Target agent has a run going in another task.
        if let Some(task) = self.running_task_of(&request.agent) {
            return Err(SwapRefusal::InRun {
                agent: request.agent.clone(),
                task,
            }
            .into());
        }

        Ok(team_id)
    }

    /// Handles a swap request from a client: checks the agent and the task, ends a run that goes on,
    /// hands the task over with [`Choice::Human`] and [`Trouble::Swap`], records the decision and log event,
    /// and returns the reply.
    ///
    /// # Errors
    /// [`OwnerError`] when the state cannot be saved or the task is lost.
    pub(super) async fn swap_request(
        &mut self,
        client: &Client,
        request: SwapRequest,
        decided_by: DecidedBy,
    ) -> Result<Result<Reply, Failure>, OwnerError> {
        let team_id = match self.check_swap_refusal(&request) {
            Ok(team_id) => team_id,
            Err(failure) => return Ok(Err(failure)),
        };

        let found = self
            .parts
            .state
            .find_task(&request.task)
            .ok_or_else(|| OwnerError::LostTask {
                task: request.task.clone(),
            })?;

        // 3. If a run of the task is going, end it as `agent stop` does.
        let was_running = self.in_flight.contains(&request.task)
            || found.member.status() == TaskStatus::Running
            || found.member.current_run().is_some();

        if was_running {
            let at = Timestamp::now(&self.parts.clock)?;
            // Keep the human's halt in the old run before settlement removes its current-run pointer.
            self.record_control_step(
                &request.task,
                at,
                &ActivityEvent::Control {
                    action: ControlAction::Stop,
                    by: client.clone(),
                },
            );
            self.record_event_at(
                at,
                &team_id,
                self.rounds_of_tasks(std::slice::from_ref(&request.task)),
                HistoryEvent::Controlled {
                    action: ControlAction::Stop,
                    target: Target::Task(request.task.clone()),
                    by: client.clone(),
                    tasks: vec![request.task.clone()],
                    decided_by: super::history::recorded_decider(&decided_by),
                },
            );
            self.stop_causes.insert(request.task.clone(), StopCause::Swap);
            self.halt(&request.task, Halt::Stop);
            self.settle_halted(std::slice::from_ref(&request.task)).await?;
        }

        let now = Timestamp::now(&self.parts.clock)?;
        let (held, status) = {
            let found = self
                .parts
                .state
                .find_task(&request.task)
                .ok_or_else(|| OwnerError::LostTask {
                    task: request.task.clone(),
                })?;
            (found.member.agent().clone(), found.member.status())
        };

        // A run may have completed naturally before the halt reached it.
        if status == TaskStatus::Done || self.closed.contains(&team_id) {
            return Ok(Err(SwapRefusal::Done { task: request.task }.into()));
        }

        // 4. Hand the task over with Choice::Human and Trouble::Swap.
        self.hand_task_over(&request.task, &request.agent, &held, Choice::Human, Trouble::Swap, now)?;

        // An account pause belongs to the old holder; a human pause belongs to the task.
        let account_released = status == TaskStatus::Paused && self.swap_releases_account_pause(&request, now);
        if account_released {
            self.wakes.remove(&request.task);
        }
        let mut events = Vec::new();
        if account_released || (was_running && status == TaskStatus::Stopped) {
            self.move_to(&request.task, &team_id, TaskStatus::Queued, &mut events)?;
        }

        // 6. Records: history decision_taken and log task_handed_over.
        log_decision(
            "swap",
            &format!("task={}, from={}", request.task, held.name()),
            &format!("agent={}", request.agent),
        );
        super::takeover::handed_over(
            &team_id,
            &request.task,
            held.name(),
            request.agent.as_str(),
            Trouble::Swap,
        );

        self.save().await?;
        for event in events {
            self.publish(now, event);
        }
        self.publish_summary(now, &team_id);
        self.look_at(&team_id);

        Ok(Ok(Reply::Applied {
            tasks: vec![request.task],
            entry: None,
        }))
    }

    /// Whether this account-held task can run under the new holder's account at `now`.
    fn swap_releases_account_pause(&self, request: &SwapRequest, now: Timestamp) -> bool {
        self.parts
            .state
            .tasks_held_by_account()
            .any(|task| task == &request.task)
            && self.account_paused_until(request.agent.as_str(), now).is_none()
            && !self.agent_is_held(request.agent.as_str(), &self.held_account_names(now))
    }
}

#[cfg(test)]
mod tests;
