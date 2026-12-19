//! Starting independent security checks of approved items.

use agent_core::decide::investigator::refused_investigators;
use agent_core::ids::TeamId;
use agent_core::kinds::Role;
use agent_core::state::{SecurityCheckState, SecurityState, Timestamp};

use super::super::{Owner, OwnerError};
use super::reviewers::Prepared;
use super::{Look, PublishError};
use crate::daemon::review::select_reviewers;

impl Owner {
    /// Starts security checks of approved items whose reviewed tip has no verdict.
    pub(super) async fn ask_security_checks(&mut self, team: &TeamId, look: &mut Look) -> Result<(), PublishError> {
        let lead = self.lead_of(team)?;
        let git = self.worktree_git(&lead.repo, &lead.task, &lead.agent)?;
        for (pr, items) in self.approved_pull_requests(team) {
            let Some(tip) = git.reviewed_tip(&pr.branch).await? else {
                continue;
            };
            let now = Timestamp::now(&self.parts.clock).map_err(OwnerError::from)?;
            let excluded = refused_investigators(&self.parts.state, &self.parts.settings.config, now);
            let Some(chosen) = select_reviewers(
                &self.parts.state,
                &self.parts.settings.config,
                team,
                std::num::NonZeroUsize::MIN,
                &excluded,
                &mut self.parts.rng,
            ) else {
                continue;
            };
            let mut prepared = Prepared::default();
            for reviewer in chosen {
                if let Err(error) = self
                    .prepare_reviewer(&git, &lead, reviewer, &tip, now, &mut prepared)
                    .await
                {
                    self.undo(&git, prepared.made()).await;
                    return Err(error);
                }
            }
            let mut next = self.parts.state.clone();
            for member in prepared.members() {
                if let Err(error) = next.add_reviewer(team, member.clone().with_role(Role::Security)) {
                    self.undo(&git, prepared.made()).await;
                    return Err(error.into());
                }
                for id in &items {
                    let mut team = next.team_mut(team).ok_or(PublishError::Lost)?;
                    let mut item = team.item_mut(*id).ok_or(PublishError::Lost)?;
                    item.set_security_check(SecurityCheckState {
                        tip: tip.clone(),
                        task: Some(member.task().clone()),
                        agent: Some(member.agent().name().parse()?),
                        state: SecurityState::Running,
                    });
                }
            }
            self.parts.state = next;
            look.changed = true;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
#[path = "security/lifecycle.rs"]
mod lifecycle_tests;

impl Owner {
    /// Restores the wake-ups of security checks that were started before a restart of the daemon: a checker whose run
    /// never left the queue is woken again, a checker that already reported is left waiting.
    #[cfg_attr(not(test), expect(dead_code, reason = "wired into the restart path by step 9.7"))]
    #[expect(clippy::unused_self, reason = "no-op stub until step 9.7 implements the recovery")]
    #[expect(
        clippy::unnecessary_wraps,
        reason = "the recovery contract returns Result; the step 9.7 implementation propagates errors"
    )]
    pub(in crate::daemon::owner) fn resume_security_checks(
        &mut self,
        _team: &TeamId,
        _look: &mut Look,
    ) -> Result<(), OwnerError> {
        Ok(())
    }
}

#[cfg(test)]
#[path = "security/recovery.rs"]
mod recovery_tests;
