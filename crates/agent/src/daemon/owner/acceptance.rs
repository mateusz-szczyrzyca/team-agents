//! `agent accept <team>`: closes a finished team whose `before_task_closes` checks are still accepting as done.
//!
//! Accepting cancels a running check job, records that the human accepted the team, closes it as the checks had passed,
//! and lets the usual closure record the team's end and clean up its merged worktrees.

use agent_core::config::StageName;
use agent_core::decide::control::DecidedBy;
use agent_core::ids::TeamId;
use agent_core::log::LogEvent;
use agent_core::protocol::{AcceptRequest, Failure, FailureKind, Reply};
use agent_core::state::{Acceptance, AcceptanceBy, Timestamp};

use super::Owner;
use super::teams::Look;
use crate::daemon::team::is_finished;

/// The refusal for a team that is not accepting, naming the team and why it cannot be accepted.
fn refused(team: &TeamId, reason: &str) -> Failure {
    Failure {
        kind: FailureKind::Refused,
        message: format!("team {team} is {reason}"),
    }
}

impl Owner {
    /// The answer to `accept`: the accepting team is closed as done, or the refusal says why not.
    ///
    /// # Errors
    /// [`OwnerError`](super::OwnerError) when the state cannot be saved.
    pub(super) async fn accept_reply(
        &mut self,
        request: AcceptRequest,
        _decided_by: DecidedBy,
    ) -> Result<Result<Reply, Failure>, super::OwnerError> {
        let team = request.team;
        let Some(found) = self.parts.state.team(&team) else {
            return Ok(Err(Failure {
                kind: FailureKind::Refused,
                message: format!("there is no team {team}"),
            }));
        };
        let acceptance = found.acceptance().cloned();
        let finished = is_finished(found);
        if self.closed.contains(&team) {
            return Ok(Err(refused(&team, "already closed")));
        }
        let checking = match acceptance {
            Some(Acceptance::Checking { .. }) => true,
            Some(Acceptance::Failed { .. }) => false,
            Some(Acceptance::Accepted { .. }) => return Ok(Err(refused(&team, "already closed"))),
            Some(Acceptance::Pending) => {
                let reason = if finished {
                    "not accepting: its closing checks have not started"
                } else {
                    "not accepting: its work is still going on"
                };
                return Ok(Err(refused(&team, reason)));
            }
            None => {
                let reason = if finished {
                    "not accepting: it has no before_task_closes checks"
                } else {
                    "not accepting: its work is still going on"
                };
                return Ok(Err(refused(&team, reason)));
            }
        };
        let lead = self.lead_of(&team)?;
        if checking {
            self.stop_gates(&lead.task);
        }
        self.watch
            .stage_observations
            .retain(|(task, stage, _, _), _| !(task == &lead.task && *stage == StageName::BeforeTaskCloses));
        let mut observations = self.parts.store.load_observations(&lead.task).await?;
        let before = observations.len();
        observations.retain(|entry| entry.stage != StageName::BeforeTaskCloses);
        if observations.len() != before {
            self.parts.store.save_observations(&lead.task, &observations).await?;
        }
        let now = Timestamp::now(&self.parts.clock)?;
        if let Some(mut found) = self.parts.state.team_mut(&team) {
            found.record_acceptance(Acceptance::Accepted {
                at: now,
                by: AcceptanceBy::Human,
            });
        }
        let mut look = Look {
            events: Vec::new(),
            changed: true,
        };
        self.close_acceptance_question_for_accept(&team, &mut look).await?;
        self.close_if_finished(&team, &mut look).await?;
        tracing::info!(
            event = LogEvent::TeamChanged.as_str(),
            team = %team,
            change = "accepted_by_human",
            "the human accepted a finished team"
        );
        self.parts.state.record_activities(Timestamp::now(&self.parts.clock)?);
        self.save().await?;
        let now = Timestamp::now(&self.parts.clock)?;
        for event in look.events {
            self.publish(now, event);
        }
        self.publish_summary(now, &team);
        if self.closed.contains(&team) {
            self.cleanup_merged_worktrees(&team).await;
        }
        self.look_at(&team);
        Ok(Ok(Reply::Accepted { team }))
    }
}
