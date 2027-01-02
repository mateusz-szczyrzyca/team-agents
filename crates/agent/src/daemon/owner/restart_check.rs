//! `agent restart-check`: what a restart of the daemon would cut now, read from the state and the stage jobs of the gate
//! service. Read-only: it changes nothing.

use agent_core::decide::restart::{RestartFacts, RoundWait, ServingWorker, blockers};
use agent_core::decide::wait::{Obligation, Waiting};
use agent_core::ids::TaskId;
use agent_core::protocol::Reply;
use agent_core::state::Timestamp;
use agent_core::state::{Participant, Team};
use agent_core::status::TaskStatus;

use super::Owner;
use super::teams::Served;

/// Whether queued runs start now. While a restart drain holds them, a round that waits only for a queued run, for a
/// pool request it has not been served, or for a queued security check is no blocker: nothing of it runs, and a restart
/// cuts none of its queued work. A pool worker or a checker that runs is still a blocker of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum QueuedRuns {
    /// No drain: a queued run starts at the next look, so its round waits for it.
    Start,
    /// A drain holds the queued runs, the pool requests and the queued security checks until its lease ends.
    Held,
}

/// Whether a round waiting for `waiting` is held by a restart drain: it waits only for work the drain keeps queued. A
/// worker or a checker that runs is not among them: it is a blocker of its own (`RestartBlocker::PoolWorker` or
/// `RestartBlocker::Run`).
fn held_by_drain(waiting: &Waiting) -> bool {
    matches!(
        waiting,
        Waiting::For(Obligation::QueuedRun | Obligation::Worker | Obligation::Security)
    )
}

impl Owner {
    /// Whether queued runs are held at the present time: [`QueuedRuns::Held`] while the restart drain's lease is in force.
    ///
    /// # Errors
    /// [`OwnerError`](super::OwnerError) when the clock cannot be read.
    pub(super) fn queued_runs(&self) -> Result<QueuedRuns, super::OwnerError> {
        let now = Timestamp::now(&self.parts.clock)?;
        Ok(if self.draining(now) {
            QueuedRuns::Held
        } else {
            QueuedRuns::Start
        })
    }

    /// The blockers of a restart now: the runs in progress, the pool workers serving a team, the idle rounds that wait
    /// for the harness, and the rounds whose stage job is queued or running. A stage job of no round, before its task
    /// starts, is not listed (see `RestartBlocker::StageJob`).
    #[cfg(test)]
    pub(super) fn restart_check(&self) -> Reply {
        self.restart_check_with(QueuedRuns::Start)
    }

    /// The blockers of a restart now, as `Owner::restart_check` lists them; `queued` says whether a drain holds the
    /// queued runs, which then block no restart.
    pub(super) fn restart_check_with(&self, queued: QueuedRuns) -> Reply {
        let mut facts = RestartFacts::default();
        if let Some(gate) = self.gate.as_ref() {
            facts.stage_jobs = gate.stage_ledger().rounds();
        }
        for team in self.parts.state.teams() {
            self.collect_team(team, &mut facts);
        }
        self.collect_serving(&mut facts);
        if queued == QueuedRuns::Held {
            facts.round_waits.retain(|wait| !held_by_drain(&wait.waiting));
        }
        Reply::RestartCheck {
            blockers: blockers(&facts),
        }
    }

    /// Adds the pool workers that serve a request of another team: their runs are in no team's crew. The team of a run is
    /// the one of its pool dispatch, else the team of the requester's task, as `all_runs_going` takes it; a run of neither
    /// is not counted there either. Sorted by task, so the blockers come in the same order each time.
    fn collect_serving(&self, facts: &mut RestartFacts) {
        let mut serving: Vec<(&TaskId, &Served)> = self.serving.iter().collect();
        serving.sort_by(|left, right| left.0.cmp(right.0));
        for (task, served) in serving {
            if self.parts.state.find_task(task).is_some() {
                continue;
            }
            let team = self.pool_dispatch.run_teams.get(task).cloned().or_else(|| {
                self.parts
                    .state
                    .find_task(&served.requester_task)
                    .map(|found| found.team.id().clone())
            });
            if let Some(team) = team {
                facts.serving.push(ServingWorker {
                    worker: served.worker.clone(),
                    team,
                });
            }
        }
    }

    /// Adds what `team` has in progress to `facts`: its running members and its idle rounds.
    fn collect_team(&self, team: &Team, facts: &mut RestartFacts) {
        let members = team
            .crew()
            .roster()
            .into_iter()
            .map(|(_, member)| member)
            .chain(team.reviewers().iter());
        for member in members.filter(|member| member.status() == TaskStatus::Running) {
            match member.agent() {
                Participant::Worker(worker) => facts.serving.push(ServingWorker {
                    worker: worker.clone(),
                    team: team.id().clone(),
                }),
                Participant::Normal(_) | Participant::Investigator(_) => facts.runs.push(member.task().clone()),
            }
        }
        for round in team.rounds() {
            let waiting = if round.is_open() {
                self.waiting_for(team, round)
            } else {
                None
            };
            if let Some(waiting) = waiting {
                facts.round_waits.push(RoundWait {
                    round: round.id().clone(),
                    waiting,
                });
            }
        }
    }
}
