//! `agent restart-check`: what a restart of the daemon would cut now, read from the state and the stage jobs of the gate
//! service. Read-only: it changes nothing.

use agent_core::decide::restart::{RestartFacts, RoundWait, ServingWorker, blockers};
use agent_core::ids::TaskId;
use agent_core::protocol::Reply;
use agent_core::state::{Participant, Team};
use agent_core::status::TaskStatus;

use super::Owner;
use super::teams::Served;
use crate::daemon::gate::{GateQueue, StageLedger};

impl Owner {
    /// The blockers of a restart now: the runs in progress, the pool workers serving a team, the idle rounds that wait
    /// for the harness, and the rounds whose stage job is queued or running.
    pub(super) fn restart_check(&self) -> Reply {
        let ledger = self.gate.as_ref().map(GateQueue::stage_ledger);
        let stage_tasks = ledger.as_deref().map(StageLedger::tasks).unwrap_or_default();
        let mut facts = RestartFacts::default();
        for team in self.parts.state.teams() {
            self.collect_team(team, &stage_tasks, &mut facts);
        }
        self.collect_serving(&mut facts);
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
            let team = self
                .pool_dispatch
                .run_teams
                .get(task)
                .cloned()
                .or_else(|| {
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

    /// Adds what `team` has in progress to `facts`: its running members, its idle rounds and its rounds with a stage job.
    fn collect_team(&self, team: &Team, stage_tasks: &[TaskId], facts: &mut RestartFacts) {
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
            let in_stage = team
                .members_in(round.id())
                .iter()
                .any(|(_, member)| stage_tasks.contains(member.task()));
            if in_stage {
                facts.stage_jobs.push(round.id().clone());
            }
        }
    }
}
