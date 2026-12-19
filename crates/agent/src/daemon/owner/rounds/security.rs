//! Starting independent security checks of approved items.

use agent_core::config::SecurityCheck;
use agent_core::decide::security::{SecurityStep, next};
use agent_core::decide::wait::Obligation;
use agent_core::ids::{BranchName, ItemId, RoundId, TeamId};
use agent_core::kinds::Role;
use agent_core::log::LogEvent;
use agent_core::state::{CommitId, ItemPhase, ItemProgress, PullRequest, SecurityCheckState, SecurityState, Timestamp};
use agent_core::status::TaskStatus;
use agent_runtime::git::{Git, Revision};
use agent_runtime::text_file::{ReplaceError, read_text_file, replace_text_file};

use super::super::{Owner, OwnerError};
use super::reviewers::Prepared;
use super::{Announcement, AutopilotNotice, Look, PublishError};
use crate::daemon::review::security_checker;
use crate::daemon::team::Why;

/// File name of the threat document copied into a checker's task directory.
pub(super) const SECURITY_DOCUMENT: &str = "security-threats.md";

/// Maximum UTF-8 threat document size, limiting memory read from the configured file.
const DOCUMENT_BYTES: usize = 1024 * 1024;

impl Owner {
    /// Starts security checks of approved items whose reviewed tip has no verdict.
    pub(super) async fn ask_security_checks(&mut self, team: &TeamId, look: &mut Look) -> Result<(), PublishError> {
        let policy = self.parts.settings.config.security().check();
        if policy == SecurityCheck::Off {
            return Ok(());
        }
        let lead = self.lead_of(team)?;
        let git = self.worktree_git(&lead.repo, &lead.task, &lead.agent)?;
        for (pr, items) in self.approved_pull_requests(team) {
            let Some(tip) = git.reviewed_tip(&pr.branch).await? else {
                continue;
            };
            let touches = match policy {
                SecurityCheck::Paths if self.some_check_undecided(team, &items, &tip) => {
                    self.touches_security_paths(&git, &self.base_branch(&lead.repo)?, &tip)
                        .await?
                }
                SecurityCheck::Paths | SecurityCheck::Always | SecurityCheck::Off => true,
            };
            for id in items {
                match self.security_step(team, id, policy, touches, &tip)? {
                    SecurityStep::Start => self.launch_security_check(team, id, &pr, &tip, look).await?,
                    SecurityStep::Skip => self.skip_security_check(team, id, &pr, &tip, look)?,
                    SecurityStep::NotAsked
                    | SecurityStep::Wait
                    | SecurityStep::Merge
                    | SecurityStep::FixPass
                    | SecurityStep::AskHuman => {}
                }
            }
        }
        Ok(())
    }

    /// Whether some item of `items` has no security check at `tip`; an unknown item counts as undecided.
    fn some_check_undecided(&self, team: &TeamId, items: &[ItemId], tip: &CommitId) -> bool {
        let Some(team) = self.parts.state.team(team) else {
            return true;
        };
        items.iter().any(|id| {
            team.item(*id)
                .is_none_or(|item| item.security.as_ref().is_none_or(|check| check.tip != *tip))
        })
    }

    /// The next security step of the approved item `id`: nothing for an item that is not approved.
    fn security_step(
        &self,
        team: &TeamId,
        id: ItemId,
        policy: SecurityCheck,
        touches: bool,
        tip: &CommitId,
    ) -> Result<SecurityStep, PublishError> {
        let item = self
            .parts
            .state
            .team(team)
            .and_then(|team| team.item(id))
            .ok_or(PublishError::Lost)?;
        if !matches!(item.phase(), ItemPhase::Approved { .. }) {
            return Ok(SecurityStep::NotAsked);
        }
        Ok(next(policy, touches, tip, item.security.as_ref()))
    }

    /// Records the security check of the approved item `id` as skipped at `tip`, and logs it.
    fn skip_security_check(
        &mut self,
        team: &TeamId,
        id: ItemId,
        pr: &PullRequest,
        tip: &CommitId,
        look: &mut Look,
    ) -> Result<(), PublishError> {
        let now = Timestamp::now(&self.parts.clock).map_err(OwnerError::from)?;
        let round = self.security_round_of(team, id)?;
        self.parts
            .state
            .team_mut(team)
            .ok_or(PublishError::Lost)?
            .item_mut(id)
            .ok_or(PublishError::Lost)?
            .set_security_check(SecurityCheckState {
                tip: tip.clone(),
                task: None,
                agent: None,
                state: SecurityState::Skipped,
            });
        // A skipped check waits for no checker, even one that a look before the tip moved was waiting for.
        self.watch.waits.remove(&round);
        self.parts.state.record_activities(now);
        look.changed = true;
        tracing::info!(event = LogEvent::SecurityCheckSkipped.as_str(), team = %team, round = %round,
            pr = %pr.number, tip = %tip,
            "a security check is skipped: its diff touches no path of the security paths");
        Ok(())
    }

    /// Starts the security check of the approved item `id` at `tip`: a free checker gets a worktree at the tip and the
    /// document, and the round waits for it. Nothing starts when no checker or no readable document is there.
    async fn launch_security_check(
        &mut self,
        team: &TeamId,
        id: ItemId,
        pr: &PullRequest,
        tip: &CommitId,
        look: &mut Look,
    ) -> Result<(), PublishError> {
        let lead = self.lead_of(team)?;
        let git = self.worktree_git(&lead.repo, &lead.task, &lead.agent)?;
        let now = Timestamp::now(&self.parts.clock).map_err(OwnerError::from)?;
        let round = self.security_round_of(team, id)?;
        let Some(checker) = security_checker(&self.parts.state, &self.parts.settings.config, team, id, now) else {
            // No free checker: the round waits for one, and the next look asks again.
            self.watch.waits.insert(round, Obligation::FreeSecurityChecker);
            return Ok(());
        };
        // A checker is chosen, so the round no longer waits for one, whether or not the check starts below.
        self.watch.waits.remove(&round);
        let source = self
            .parts
            .store
            .home()
            .root()
            .join(self.parts.settings.config.security().document());
        let loaded =
            read_text_file(&source, DOCUMENT_BYTES)
                .await
                .map_err(|source_error| PublishError::SecurityDocument {
                    path: source.clone(),
                    source: source_error,
                })?;
        let Some(document) = loaded else {
            return self.announce_missing_document(team, pr, &source, tip, &round, now);
        };
        let mut prepared = Prepared::default();
        let result = async {
            self.prepare_reviewer(&git, &lead, checker, tip, now, &mut prepared)
                .await?;
            let review = prepared.reviews().first().ok_or(PublishError::Lost)?;
            let task = &review.task;
            let directory = self.parts.store.home().task_dir(task);
            tokio::fs::create_dir_all(&directory)
                .await
                .map_err(|source| ReplaceError::Write {
                    path: directory.clone(),
                    source,
                })?;
            replace_text_file(&directory.join(SECURITY_DOCUMENT), &document.text, 0o600).await?;
            let mut state = self.parts.state.clone();
            for member in prepared.members() {
                state.add_reviewer(team, member.clone().with_role(Role::Security))?;
            }
            state
                .team_mut(team)
                .ok_or(PublishError::Lost)?
                .item_mut(id)
                .ok_or(PublishError::Lost)?
                .set_security_check(SecurityCheckState {
                    tip: tip.clone(),
                    task: Some(task.clone()),
                    agent: Some(review.reviewer.as_str().parse()?),
                    state: SecurityState::Running,
                });
            state.record_activities(now);
            let previous = std::mem::replace(&mut self.parts.state, state);
            if let Err(error) = self.release(task, Why::Security, look) {
                self.parts.state = previous;
                return Err(error.into());
            }
            look.changed = true;
            tracing::info!(event = LogEvent::SecurityCheckStarted.as_str(), team = %team, round = %round,
                task = %task, agent = %review.reviewer, pr = %pr.number, tip = %tip,
                "an investigator starts the security check of an approved pull request");
            Ok::<(), PublishError>(())
        }
        .await;
        if let Err(error) = result {
            self.undo(&git, prepared.made()).await;
            return Err(error);
        }
        Ok(())
    }

    /// What an approved item with a security check waits for: its checker runs (the round waits for the verdict), or the
    /// human decides (the checker asks a question, or its verdict holds the merge: a block or a refusal).
    pub(in crate::daemon::owner) fn security_check_obligation(progress: &ItemProgress) -> Option<Obligation> {
        match progress.security.as_ref()?.state {
            SecurityState::Running => Some(Obligation::Security),
            SecurityState::AskingHuman { .. } | SecurityState::Blocked | SecurityState::Refused => {
                Some(Obligation::Human)
            }
            SecurityState::Passed | SecurityState::Skipped | SecurityState::Allowed => None,
        }
    }

    /// The round of the approved item `id` of `team`, which waits for its security check.
    fn security_round_of(&self, team: &TeamId, id: ItemId) -> Result<RoundId, PublishError> {
        self.parts
            .state
            .team(team)
            .and_then(|team| team.round_of(id))
            .map(|round| round.id().clone())
            .ok_or(PublishError::Lost)
    }

    /// Tells the human once that the threat document at `path` is missing: the item waits until it is there.
    fn announce_missing_document(
        &mut self,
        team: &TeamId,
        pr: &PullRequest,
        path: &std::path::Path,
        tip: &CommitId,
        round: &RoundId,
        now: Timestamp,
    ) -> Result<(), PublishError> {
        // Without GitHub there are no texts to tell with: the next look tells the human.
        let Some(pulls) = self.pulls.clone() else {
            return Ok(());
        };
        let announcement = Announcement::SecurityDocument {
            team: team.clone(),
            pr: pr.number,
        };
        if !self.watch.announced.insert(announcement) {
            return Ok(());
        }
        tracing::info!(event = LogEvent::SecurityCheckEnded.as_str(), team = %team, round = %round,
            task = "", agent = "", pr = %pr.number, tip = %tip, verdict = "document_missing", findings = 0,
            "the security document is missing: the checker is not started");
        let lead = self.lead_of(team)?;
        let reason = format!("the security document is missing at {}", path.display());
        let values = agent_core::prompt::Variables::new()
            .with("team", team.as_str())
            .and_then(|values| values.with("pr", pr.number.to_string()))
            .and_then(|values| values.with("task", lead.task.as_str()))
            .and_then(|values| values.with("reason", reason));
        self.tell_human(&pulls, AutopilotNotice::Security, values, &lead, now);
        Ok(())
    }

    /// Whether the diff of `tip` against the base branch `base` touches a path of `[security] paths`.
    async fn touches_security_paths(&self, git: &Git, base: &BranchName, tip: &CommitId) -> Result<bool, PublishError> {
        let merge_base = git
            .merge_base(&Revision::RemoteBranch(base.clone()), &Revision::Commit(tip.clone()))
            .await?;
        let changed = git.changed_between(&merge_base, tip).await?;
        let patterns = self.parts.settings.config.security().paths();
        Ok(changed.iter().any(|path| patterns.matches(path)))
    }

    /// Restores queued security checks after a restart without requeuing reports awaiting settlement.
    pub(in crate::daemon::owner) fn resume_security_checks(
        &mut self,
        team: &TeamId,
        look: &mut Look,
    ) -> Result<(), OwnerError> {
        if self.parts.settings.config.security().check() == SecurityCheck::Off {
            return Ok(());
        }
        let tasks: Vec<_> = self
            .parts
            .state
            .team(team)
            .into_iter()
            .flat_map(agent_core::state::Team::items)
            .filter_map(|item| {
                let check = item.security.as_ref()?;
                let task = check.task.as_ref()?;
                let found = self.parts.state.find_task(task)?;
                (check.state == SecurityState::Running
                    && found.role == Role::Security
                    && found.member.status() == TaskStatus::Queued)
                    .then(|| task.clone())
            })
            .collect();
        for task in tasks {
            self.release(&task, Why::Security, look)?;
        }
        Ok(())
    }

    /// Recovers security wake-ups of every team before startup schedules their runs.
    pub(in crate::daemon::owner) async fn recover_security_checks(&mut self) -> Result<(), OwnerError> {
        if self.parts.settings.config.security().check() == SecurityCheck::Off {
            return Ok(());
        }
        let teams: Vec<_> = self.parts.state.teams().iter().map(|team| team.id().clone()).collect();
        for team in teams {
            let mut look = Look::default();
            self.resume_security_checks(&team, &mut look)?;
            self.finish_look(&team, look).await?;
        }
        Ok(())
    }
}

mod verdict;

#[cfg(test)]
mod tests;

#[cfg(test)]
#[path = "security/lifecycle.rs"]
mod lifecycle_tests;

#[cfg(test)]
#[path = "security/recovery.rs"]
mod recovery_tests;

#[cfg(test)]
pub(super) use tests::events::{
    record_security_check_ended_events, record_security_check_events, record_security_check_skipped_events,
};
