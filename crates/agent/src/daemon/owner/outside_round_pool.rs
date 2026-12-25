//! Eligibility of pool workers follows their requester's work without inheriting coordinator privileges.

use agent_core::decide::visible::{RunPermit, RunRole, run_permit};
use agent_core::ids::{RoundId, RunId, TaskId, TeamId};
use agent_core::log::LogEvent;
use agent_core::state::{StopCause, Timestamp};
use agent_runtime::agentbus::DelegationRequest;
use agent_runtime::outside_round_notice::{self as notice, Record};

use super::super::outside_round::{When, in_open_round, rounds_text};
use super::super::{Owner, OwnerError, round_state};
use super::{Outbound, Served, answer_jobs};
use crate::daemon::control::Halt;
use crate::daemon::team::{RequestOutcome, WorkerEnd};

/// Whether the task is starting its first pool attempt or continuing earlier work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::daemon::owner) enum PoolAttempt {
    /// A task without a previous pool run may become available while a team round is open.
    Initial,
    /// Retained and retry attempts require ordinary round membership.
    Repeated,
}

/// The identity and round evidence retained across settlement of a pool run.
struct StoppedPool {
    /// Pool task whose run cannot continue.
    task: TaskId,
    /// Team owning the request.
    team: TeamId,
    /// Request and agent identity, otherwise removed by settlement.
    served: Served,
    /// The requester's currently recorded run rounds.
    rounds: Vec<RoundId>,
    /// The attempt that was stopped, absent when admission refused it.
    run: Option<RunId>,
}

impl Owner {
    /// Pool workers inherit work membership, never their requester's coordinator privilege.
    fn pool_run_permit(
        &self,
        requester: &TaskId,
        attempt: PoolAttempt,
    ) -> Result<(RunPermit, Vec<RoundId>), OwnerError> {
        let Some(found) = self.parts.state.find_task(requester) else {
            return Ok((RunPermit::OutsideRound, Vec::new()));
        };
        let rounds = round_state::rounds_for(&self.parts.state, requester, None)?;
        let covered = found.team.rounds().is_empty()
            || in_open_round(found.team, requester, &rounds)
            || (attempt == PoolAttempt::Initial && found.team.open_rounds().next().is_some());
        Ok((run_permit(RunRole::Other, covered), rounds))
    }

    /// Ends a denied request through the ordinary failed-worker reply, without stopping its requester.
    pub(in crate::daemon::owner) async fn admit_pool_run(
        &mut self,
        request: &DelegationRequest,
        worker: &agent_core::ids::AgentName,
        task: &TaskId,
        attempt: PoolAttempt,
    ) -> Result<RunPermit, OwnerError> {
        // An agent stage check belongs to a stage, not to a round: `after_pr_merged` and `before_task_closes` run
        // after every round of the team is closed, so a round-based admission would refuse the check and it would
        // never record a result. It is admitted on its own.
        if self.is_agent_stage_request(request.id) {
            return Ok(RunPermit::Allowed);
        }
        let (permit, rounds) = self.pool_run_permit(&request.from_task, attempt)?;
        if permit == RunPermit::Allowed {
            return Ok(RunPermit::Allowed);
        }
        let found = self
            .parts
            .state
            .find_task(&request.from_task)
            .ok_or_else(|| OwnerError::LostTask {
                task: request.from_task.clone(),
            })?;
        let stopped = StoppedPool {
            task: task.clone(),
            team: found.team.id().clone(),
            served: Served {
                request: request.id,
                requester: request.from.clone(),
                requester_task: request.from_task.clone(),
                worker: worker.clone(),
                started: Timestamp::now(&self.parts.clock)?,
                base: None,
            },
            rounds,
            run: None,
        };
        for job in answer_jobs(
            &self.parts.team_texts,
            &stopped.served,
            RequestOutcome::Failed {
                how: WorkerEnd::Stopped,
                said: None,
            },
        )? {
            self.outbox.push_back(Outbound {
                team: stopped.team.clone(),
                job,
            });
        }
        self.answered_requests.insert(request.id);
        self.note_pool_outside_round(&stopped, When::Start).await?;
        Ok(RunPermit::OutsideRound)
    }

    /// Stops every denied pool run before doing fallible notice bookkeeping.
    pub(in crate::daemon::owner) async fn stop_pool_runs_outside_rounds(
        &mut self,
        team: &TeamId,
    ) -> Result<(), OwnerError> {
        let mut stopped = Vec::new();
        for (task, served) in &self.serving {
            if self.parts.state.find_task(task).is_some()
                || self.pool_dispatch.run_teams.get(task) != Some(team)
                || !self.in_flight.contains(task)
                // An agent stage check is admitted on its own, so a closed round must not stop its run.
                || self.is_agent_stage_request(served.request)
            {
                continue;
            }
            let attempt = if self.pool_dispatch.first_runs.contains(task) {
                PoolAttempt::Initial
            } else {
                PoolAttempt::Repeated
            };
            let (permit, rounds) = self.pool_run_permit(&served.requester_task, attempt)?;
            if permit == RunPermit::OutsideRound {
                stopped.push(StoppedPool {
                    task: task.clone(),
                    team: team.clone(),
                    served: served.clone(),
                    rounds,
                    run: self.request_runs.get(task).cloned(),
                });
            }
        }
        let tasks: Vec<TaskId> = stopped.iter().map(|stop| stop.task.clone()).collect();
        for task in &tasks {
            self.stop_causes.insert(task.clone(), StopCause::OutsideRound);
            self.halt(task, Halt::Stop);
        }
        self.settle_halted(&tasks).await?;
        for stop in &stopped {
            self.note_pool_outside_round(stop, When::Running).await?;
        }
        Ok(())
    }

    /// A later actual in-round attempt makes its task's next outside-round stop worth another notice.
    pub(in crate::daemon::owner) async fn rearm_pool_notice(
        &self,
        request: &DelegationRequest,
        task: &TaskId,
        run: &RunId,
    ) -> Result<(), OwnerError> {
        let Some(found) = self.parts.state.find_task(&request.from_task) else {
            return Ok(());
        };
        let rounds = round_state::rounds_for(&self.parts.state, &request.from_task, None)?;
        if !in_open_round(found.team, &request.from_task, &rounds) {
            return Ok(());
        }
        let directory = self.parts.store.home().task_dir(task);
        if let Some(mut record) = notice::read(&directory).await? {
            record.rearmed_by = Some(run.clone());
            notice::write(&directory, &record).await?;
        }
        Ok(())
    }

    /// The event is per stopped attempt; the durable human notification is per admitted task epoch.
    async fn note_pool_outside_round(&mut self, stop: &StoppedPool, when: When) -> Result<(), OwnerError> {
        let rounds = rounds_text(&stop.rounds);
        let when = match when {
            When::Start => "start",
            When::Running => "running",
        };
        tracing::info!(
            event = LogEvent::RunOutsideRound.as_str(),
            task = %stop.task, team = %stop.team, agent = %stop.served.worker,
            rounds = %rounds, when,
            "a run outside an open round was stopped"
        );
        let directory = self.parts.store.home().task_dir(&stop.task);
        if notice::read(&directory)
            .await?
            .is_some_and(|record| record.rearmed_by.is_none())
        {
            return Ok(());
        }
        notice::write(
            &directory,
            &Record {
                after: stop.run.clone(),
                rearmed_by: None,
            },
        )
        .await?;
        self.tell_outside_round(&stop.task, &stop.team, stop.served.worker.as_str(), &stop.rounds)
            .await;
        Ok(())
    }
}

#[cfg(test)]
#[path = "outside_round_pool_tests.rs"]
mod tests;
