//! Starting independent security checks of approved items.

use std::collections::BTreeSet;

use agent_core::config::SecurityCheck;
use agent_core::decide::limit::Decision;
use agent_core::decide::pool::provider_of;
use agent_core::decide::reviewer::{Awaited, quiet_since, replace_after_refusal, replace_for_account_hold};
use agent_core::decide::security::{SecurityStep, current_check, next};
use agent_core::decide::wait::Obligation;
use agent_core::ids::{AgentName, BranchName, ItemId, RoundId, TaskId, TeamId};
use agent_core::kinds::Role;
use agent_core::log::LogEvent;
use agent_core::state::{
    CommitId, IdleCause, ItemPhase, ItemProgress, PullRequest, SecurityCheckState, SecurityState, State, Timestamp,
};
use agent_core::status::TaskStatus;
use agent_runtime::git::{Git, Revision};
use agent_runtime::text_file::{ReplaceError, read_text_file, replace_text_file};

use super::super::{Owner, OwnerError};
use super::reviewers::Prepared;
use super::{Lead, Look, PublishError};
use crate::daemon::review::{Reviewer, investigator_of, security_checker};
use crate::daemon::team::Why;
use verdict::{Asking, report_pass};

/// File name of the threat document copied into a checker's task directory.
pub(super) const SECURITY_DOCUMENT: &str = "security-threats.md";

/// Maximum UTF-8 threat document size, limiting memory read from the configured file.
const DOCUMENT_BYTES: usize = 1024 * 1024;

/// A security checker that must be replaced: its agent and, when the refusal rule or an account hold changed it, the
/// provider whose other investigators meet the same refusal.
struct FailedChecker {
    /// The agent whose task failed, was refused or is held.
    agent: AgentName,
    /// The provider whose investigators are not a replacement after a refusal or a long account hold.
    refused_provider: Option<String>,
}

/// A threat document that cannot be read, and the approved item whose check it holds back: the question names the
/// path and the reason.
struct Unreadable<'a> {
    /// The team of the item.
    team: &'a TeamId,
    /// The approved item whose check cannot start.
    id: ItemId,
    /// The pull request of the item.
    pr: &'a PullRequest,
    /// The configured path of the document, as the question names it.
    path: &'a std::path::Path,
    /// The reviewed tip the checker would have checked.
    tip: &'a CommitId,
    /// Why the document cannot be read: the file does not exist, or the read failed.
    reason: String,
}

impl Owner {
    /// Starts security checks of approved items whose reviewed tip has no verdict.
    pub(super) async fn ask_security_checks(&mut self, team: &TeamId, look: &mut Look) -> Result<(), PublishError> {
        let policy = self.config_for_team(team).security().check();
        if policy == SecurityCheck::Off {
            return Ok(());
        }
        let now = Timestamp::now(&self.parts.clock).map_err(OwnerError::from)?;
        let lead = self.lead_of(team)?;
        let git = self.worktree_git(&lead.repo, &lead.task, &lead.agent)?;
        for (pr, items) in self.approved_pull_requests(team) {
            let Some(tip) = git.reviewed_tip(&pr.branch).await? else {
                continue;
            };
            let touches = match policy {
                SecurityCheck::Paths if self.some_check_undecided(team, &items, &tip) => {
                    self.touches_security_paths(team, &git, &self.base_branch(&lead.repo)?, &tip)
                        .await?
                }
                SecurityCheck::Paths | SecurityCheck::Always | SecurityCheck::Off => true,
            };
            for id in items {
                if let Some(failed) = self.failed_checker(team, id, now) {
                    // A checker whose run failed is replaced by another agent, and never by this one again.
                    self.watch
                        .security_failed
                        .entry((team.clone(), id))
                        .or_default()
                        .insert(failed.agent);
                    self.launch_security_check(team, id, &pr, &tip, look, failed.refused_provider.as_deref())
                        .await?;
                    continue;
                }
                match self.security_step(team, id, policy, touches, &tip)? {
                    SecurityStep::Start => {
                        self.watch.security_failed.remove(&(team.clone(), id));
                        self.launch_security_check(team, id, &pr, &tip, look, None).await?;
                    }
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

    /// The agents that cannot be the checker of the item `id` of `team`: those that already failed this check, and the
    /// investigators of the provider that refused the checker when `refused_provider` is set.
    fn excluded_checkers(&self, team: &TeamId, id: ItemId, refused_provider: Option<&str>) -> BTreeSet<AgentName> {
        let mut failed = self
            .watch
            .security_failed
            .get(&(team.clone(), id))
            .cloned()
            .unwrap_or_default();
        if let Some(provider) = refused_provider {
            failed.extend(
                self.on_provider(provider)
                    .into_iter()
                    .map(|name| AgentName::from(&name)),
            );
        }
        failed
    }

    /// The agent of the security check of the approved item `id` whose checker must be replaced: its run failed, its
    /// provider refused it, or its account is held longer than the replacement limit. The check then waits for another
    /// checker, and the agent that failed is never chosen again for this check.
    fn failed_checker(&self, team: &TeamId, id: ItemId, now: Timestamp) -> Option<FailedChecker> {
        let check = self
            .parts
            .state
            .team(team)
            .and_then(|team| team.item(id))
            .and_then(|item| item.security.as_ref())
            .filter(|check| check.state == SecurityState::Running)?;
        let agent = check.agent.clone()?;
        let task = check.task.as_ref()?;
        let found = self.parts.state.find_task(task)?;
        if found.member.status() == TaskStatus::Failed {
            return Some(FailedChecker {
                agent,
                refused_provider: None,
            });
        }
        let patience = self.config_for_team(team).review().replace_after_minutes.as_duration();
        let lead = self
            .parts
            .state
            .team(team)
            .and_then(|team| team.crew().roster().first().map(|(_, member)| member.status()))
            .unwrap_or(TaskStatus::Running);
        let runs = found.member.runs();
        let requested_at = runs.first().map_or(now, agent_core::state::Run::started_at);
        let since = quiet_since(runs.iter().map(agent_core::state::Run::state), requested_at);
        let quiet_for = std::time::Duration::try_from(now.as_utc() - since.as_utc()).unwrap_or_default();
        let awaited = Awaited {
            reviewer: found.member.status(),
            lead,
            quiet_for,
            patience,
        };
        let refusal = self.refusal_of(found.member);
        let hold_until = self
            .account_named(found.member.agent().name())
            .and_then(|account| self.parts.state.account_hold_until(&account));
        let wait_limit =
            time::Duration::minutes(i64::from(self.parts.settings.config.replacement().limit_wait_minutes()));
        let held = replace_for_account_hold(&awaited, hold_until, now, wait_limit);
        if held || replace_after_refusal(&awaited, refusal) {
            let refused_provider = (held || refusal == Some(Decision::ChangeAgent))
                .then(|| {
                    investigator_of(found.member)
                        .and_then(|name| self.parts.settings.config.investigators().get(name))
                        .map(|config| provider_of(config.cli, config.model.as_ref()).to_owned())
                })
                .flatten();
            return Some(FailedChecker {
                agent,
                refused_provider,
            });
        }
        None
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
        let current = current_check(item.security.as_ref(), item.fix_passes().len());
        Ok(next(policy, touches, tip, current))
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
                fix_passes: None,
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
        refused_provider: Option<&str>,
    ) -> Result<(), PublishError> {
        let lead = self.lead_of(team)?;
        let git = self.worktree_git(&lead.repo, &lead.task, &lead.agent)?;
        let now = Timestamp::now(&self.parts.clock).map_err(OwnerError::from)?;
        let round = self.security_round_of(team, id)?;
        let failed = self.excluded_checkers(team, id, refused_provider);
        let Some(checker) = security_checker(&self.parts.state, &self.parts.settings.config, team, id, now, &failed)
        else {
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
            .join(self.config_for_team(team).security().document());
        let document = match read_text_file(&source, DOCUMENT_BYTES).await {
            Ok(Some(document)) => document,
            Ok(None) => {
                let unreadable = Unreadable {
                    team,
                    id,
                    pr,
                    path: &source,
                    tip,
                    reason: "the file does not exist".to_owned(),
                };
                return self
                    .ask_unreadable_document(&git, &lead, checker, &unreadable, now)
                    .await;
            }
            // A document that is too large or not UTF-8 fails the round, as it always did: only a missing file is asked.
            Err(source_error) => {
                return Err(PublishError::SecurityDocument {
                    path: source.clone(),
                    source: source_error,
                });
            }
        };
        let mut prepared = Prepared::default();
        let result = async {
            self.prepare_reviewer(&git, &lead, checker, tip, now, &mut prepared)
                .await?;
            let review = prepared.reviews().first().ok_or(PublishError::Lost)?;
            let task = &review.task;
            // A new check gets its own correction run even when the checker's task is reused from an earlier check.
            self.watch.bounces.remove(task);
            let directory = self.parts.store.home().task_dir(task);
            tokio::fs::create_dir_all(&directory)
                .await
                .map_err(|source| ReplaceError::Write {
                    path: directory.clone(),
                    source,
                })?;
            replace_text_file(&directory.join(SECURITY_DOCUMENT), &document.text, 0o600).await?;
            let previous_task = self.previous_checker_task(team, id);
            let mut state = self.parts.state.clone();
            for member in prepared.members() {
                state.add_reviewer(team, member.clone().with_role(Role::Security))?;
            }
            stop_replaced_checker(&mut state, previous_task, task)?;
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
                    fix_passes: None,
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

    /// The checker task of the item's current security check, if it has one.
    fn previous_checker_task(&self, team: &TeamId, id: ItemId) -> Option<TaskId> {
        self.parts.state.team(team)?.item(id)?.security.as_ref()?.task.clone()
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

    /// Asks the human about a threat document that cannot be read. The checker is prepared at the tip as a run is, but
    /// its run never starts: its task stops with the question on it, and the check holds the merge until the answer.
    async fn ask_unreadable_document(
        &mut self,
        git: &Git,
        lead: &Lead,
        checker: Reviewer,
        unreadable: &Unreadable<'_>,
        now: Timestamp,
    ) -> Result<(), PublishError> {
        // Without GitHub there are no texts for the question: the next look asks, as the checker is not started yet.
        let Some(pulls) = self.pulls.clone() else {
            return Ok(());
        };
        let previous_task = self.previous_checker_task(unreadable.team, unreadable.id);
        let mut prepared = Prepared::default();
        let result = async {
            self.prepare_reviewer(git, lead, checker, unreadable.tip, now, &mut prepared)
                .await?;
            let review = prepared.reviews().first().ok_or(PublishError::Lost)?;
            let task = review.task.clone();
            let check = SecurityCheckState {
                tip: unreadable.tip.clone(),
                task: Some(task.clone()),
                agent: Some(review.reviewer.as_str().parse()?),
                state: SecurityState::Running,
                fix_passes: None,
            };
            let mut state = self.parts.state.clone();
            for member in prepared.members() {
                state.add_reviewer(unreadable.team, member.clone().with_role(Role::Security))?;
            }
            stop_replaced_checker(&mut state, previous_task, &task)?;
            state
                .team_mut(unreadable.team)
                .ok_or(PublishError::Lost)?
                .item_mut(unreadable.id)
                .ok_or(PublishError::Lost)?
                .set_security_check(check.clone());
            state.record_activities(now);
            let reason = format!(
                "the security document cannot be read at {}: {}",
                unreadable.path.display(),
                unreadable.reason
            );
            // The diagnostic is kept as the checker's report: a refusal of the question turns it into the fix
            // pass's finding, and no checker has run to write a report of its own. It is written before the state
            // is replaced, so a failed write leaves the state and the worktree as they were.
            let pass = self
                .parts
                .state
                .team(unreadable.team)
                .and_then(|team| team.item(unreadable.id))
                .map(report_pass)
                .ok_or_else(|| OwnerError::LostItem {
                    team: unreadable.team.clone(),
                    item: unreadable.id,
                })?;
            self.parts
                .store
                .save_review_report(&task, unreadable.pr.number, pass, &reason)
                .await?;
            let previous = std::mem::replace(&mut self.parts.state, state);
            let asked = self.locate(&task).map_err(PublishError::from);
            let outcome = match asked {
                Ok(located) => {
                    let asking = Asking {
                        id: unreadable.id,
                        pr: unreadable.pr,
                        check: &check,
                        answer: "ASK HUMAN",
                        reason: &reason,
                    };
                    match self.log_ended(&located, unreadable.id, &check, "document_missing", 0) {
                        Ok(()) => self
                            .ask_security_question(&pulls, &located, asking, now)
                            .await
                            .map_err(PublishError::from),
                        Err(error) => Err(PublishError::from(error)),
                    }
                }
                Err(error) => Err(error),
            };
            if let Err(error) = outcome {
                self.parts.state = previous;
                return Err(error);
            }
            Ok::<(), PublishError>(())
        }
        .await;
        if let Err(error) = result {
            self.undo(git, prepared.made()).await;
            return Err(error);
        }
        Ok(())
    }

    /// Whether the diff of `tip` against the base branch `base` touches a path of `[security] paths`.
    async fn touches_security_paths(
        &self,
        team: &TeamId,
        git: &Git,
        base: &BranchName,
        tip: &CommitId,
    ) -> Result<bool, PublishError> {
        let merge_base = git
            .merge_base(&Revision::RemoteBranch(base.clone()), &Revision::Commit(tip.clone()))
            .await?;
        let changed = git.changed_between(&merge_base, tip).await?;
        let patterns = self.config_for_team(team).security().paths();
        Ok(changed.iter().any(|path| patterns.matches(path)))
    }

    /// Restores queued security checks after a restart without requeuing reports awaiting settlement.
    pub(in crate::daemon::owner) fn resume_security_checks(
        &mut self,
        team: &TeamId,
        look: &mut Look,
    ) -> Result<(), OwnerError> {
        if self.config_for_team(team).security().check() == SecurityCheck::Off {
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
        let teams: Vec<_> = self
            .parts
            .state
            .teams()
            .iter()
            .filter(|team| self.config_for_team(team.id()).security().check() != SecurityCheck::Off)
            .map(|team| team.id().clone())
            .collect();
        for team in teams {
            let mut look = Look::default();
            self.resume_security_checks(&team, &mut look)?;
            self.finish_look(&team, look).await?;
        }
        Ok(())
    }
}

/// Stops the replaced checker task `previous` when it is paused or queued, so it cannot start once its pause or its
/// account's hold ends, and releases it from its account; the new task `task` is not stopped.
fn stop_replaced_checker(state: &mut State, previous: Option<TaskId>, task: &TaskId) -> Result<(), OwnerError> {
    if let Some(previous) = previous.filter(|previous| previous != task)
        && let Some((_, mut old)) = state.find_task_mut(&previous)
        && matches!(old.status(), TaskStatus::Paused | TaskStatus::Queued)
    {
        old.transition(TaskStatus::Stopped)
            .map_err(|source| OwnerError::Status {
                task: previous.clone(),
                source,
            })?;
        old.set_idle(Some(IdleCause::NoReview));
        state.release_task_from_account(&previous);
    }
    Ok(())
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
