//! Harness verification of coordinator delivery claims before publication.

use agent_core::config::PublicationMode;
use agent_core::decide::delivery::{
    DeliveryAction, DeliveryObservation, DeliveryReportFacts, DeliveryVerdict, bind_delivery, delivery_action,
    delivery_report, evaluate_delivery_report,
};
use agent_core::history::HistoryEvent;
use agent_core::ids::{BranchName, RoundId, TaskId, TeamId};
use agent_core::log::LogEvent;
use agent_core::prompt::{AutopilotPrompt, TeamPrompt, Variables};
use agent_core::protocol::EventKind;
use agent_core::state::{ItemPhase, MergeReceipt, PrNumber, RoundEnd, Timestamp};
use agent_core::status::TaskStatus;
use agent_runtime::agentbus::{Outgoing, Recipient};
use agent_runtime::git::{DeliveryGitError, DeliveryRead, Revision};
use agent_runtime::github::PullState;
use agent_runtime::process::error_chain;

use super::super::teams::Look;
use super::super::{Owner, OwnerError};
use super::{PublishError, Pulls};
use crate::daemon::team::{Why, agent_name, item_branch};

/// Why a checked delivery cannot be retained or its correction rendered.
#[derive(Debug, thiserror::Error)]
pub(crate) enum DeliveryDaemonError {
    /// The checked state rejected ending a claim.
    #[error(transparent)]
    End(#[from] agent_core::state::EndDeliveryError),
    /// The recovery notification could not be rendered.
    #[error("cannot render delivery closure message")]
    TeamText(#[from] agent_runtime::team_prompts::RenderTeamTextError),
    /// The checked state rejected a claim.
    #[error(transparent)]
    Deliver(#[from] agent_core::state::DeliverRoundError),
    /// The checked state rejected a completion.
    #[error(transparent)]
    Complete(#[from] agent_core::state::CompleteDeliveryError),
    /// A correction variable was invalid.
    #[error("cannot prepare delivery correction")]
    Variable(#[from] agent_core::prompt::VariablesError),
    /// The loaded correction could not be rendered.
    #[error("cannot render delivery correction")]
    Render(#[from] agent_runtime::autopilot_prompts::RenderAutopilotTextError),
    /// The correction used without an enabled autopilot could not be rendered.
    #[error("cannot render delivery correction without GitHub")]
    Catalog(#[from] agent_core::prompt::PromptError),
}

/// Why the harness refused a claim; no delivery state has changed yet.
#[derive(Debug, thiserror::Error)]
enum ClaimError {
    /// The marker did not follow the coordinator outcome protocol.
    #[error(transparent)]
    Report(#[from] agent_core::decide::delivery::DeliveryReportError),
    /// The ended run did not identify one working item.
    #[error(transparent)]
    Binding(#[from] agent_core::decide::delivery::DeliveryBindingError),
    /// The named PR did not belong to this team.
    #[error(transparent)]
    Team(#[from] agent_core::state::DeliverRoundError),
    /// The member no longer owns an available item checkout.
    #[error("the reported item has no available member checkout")]
    Member,
    /// GitHub cannot be consulted without credentials.
    #[error("GitHub is not configured for checking delivery claims")]
    Disabled,
    /// Repository configuration or a git operation could not be read.
    #[error("cannot prepare the delivery repository")]
    Repository(#[from] PublishError),
    /// Git could not establish the claimed containment.
    #[error(transparent)]
    Git(#[from] DeliveryGitError),
    /// The PR could not be read from GitHub.
    #[error("cannot read the delivering pull request")]
    GitHub(#[from] agent_runtime::github::GitHubError),
    /// An unmerged PR cannot deliver work.
    #[error("the delivering pull request is not merged")]
    Unmerged,
    /// A closed PR cannot deliver work until it is merged.
    #[error("the delivering pull request was closed without merging")]
    Closed,
    /// The stored team PR and the repository's PR disagree.
    #[error("the delivering pull request does not use its recorded team branch")]
    Branch,
    /// The PR belongs to another repository.
    #[error("the delivering pull request belongs to another repository")]
    ForeignRepository,
    /// The PR branch does not match the item's or part's branch.
    #[error("the delivering pull request does not use the task's or part's branch")]
    ForeignBranch,
    /// In the per-item mode every item is published from its own branch, so no item is delivered through another's PR.
    #[error("this team publishes each item from its own branch; nothing is delivered through another pull request")]
    PerItemTeam,
    /// A persisted holder name cannot identify a branch.
    #[error("cannot identify the original delivery holder")]
    HolderName(#[from] agent_core::ids::InvalidName),
    /// A persisted item cannot identify a branch.
    #[error("cannot identify the delivery branch")]
    BranchName(#[from] agent_core::ids::InvalidBranchName),
    /// The clock produced an invalid timestamp.
    #[error(transparent)]
    Clock(#[from] agent_core::state::InvalidTimestamp),
}

impl Owner {
    /// Verifies a claim from the run that just ended, before any gate or publication.
    pub(in crate::daemon::owner) async fn read_delivery_claim(
        &mut self,
        task: &TaskId,
        team: &TeamId,
        message: &str,
    ) -> Result<(), OwnerError> {
        let claim = match delivery_report(message) {
            Ok(None) => return Ok(()),
            Ok(Some(number)) => self.check_delivery_claim(task, team, number).await,
            Err(error) => Err(ClaimError::Report(error)),
        };
        let mut look = Look::default();
        match claim {
            Ok((round, pr, receipt)) => {
                let number = pr.number;
                self.parts
                    .state
                    .team_mut(team)
                    .ok_or_else(|| OwnerError::LostTeam { team: team.clone() })?
                    .deliver_round_with_pr(&round, pr)
                    .map_err(DeliveryDaemonError::from)?;
                look.changed = true;
                if let Some(receipt) = receipt {
                    let now = Timestamp::now(&self.parts.clock)?;
                    self.finish_delivery(team, &round, now, &mut look, Some(&receipt))?;
                }
                tracing::info!(event = LogEvent::RoundChanged.as_str(), %team, %round, pr = %number,
                    change = "delivery_accepted", "the harness verified a delivery claim");
            }
            Err(error) => {
                tracing::warn!(event = LogEvent::RoundChanged.as_str(), %team,
                    change = "delivery_refused", error = %error_chain(&error), "a delivery claim was refused");
                let values = Variables::new()
                    .with("reason", error_chain(&error))
                    .map_err(DeliveryDaemonError::from)?;
                let text = match &self.pulls {
                    Some(pulls) => pulls
                        .texts()
                        .render(AutopilotPrompt::DeliveryRefused, &values)
                        .map_err(DeliveryDaemonError::from)?,
                    None => AutopilotPrompt::DeliveryRefused
                        .spec()
                        .render(
                            include_str!("../../../../../../prompts/harness/pr/delivery-refused.md"),
                            &values,
                        )
                        .map_err(DeliveryDaemonError::from)?,
                };
                self.release(task, Why::Gate(text), &mut look)?;
            }
        }
        self.parts.state.record_activities(Timestamp::now(&self.parts.clock)?);
        self.save().await?;
        let now = Timestamp::now(&self.parts.clock)?;
        for event in look.events {
            self.publish(now, event);
        }
        self.look_at(team);
        Ok(())
    }

    /// Reads team ownership and clean branch containment without modifying round state.
    async fn check_delivery_claim(
        &mut self,
        task: &TaskId,
        team_id: &TeamId,
        number: PrNumber,
    ) -> Result<(RoundId, agent_core::state::PullRequest, Option<MergeReceipt>), ClaimError> {
        let team = self.parts.state.team(team_id).ok_or(ClaimError::Member)?;
        if team.publication() == PublicationMode::PerItem {
            return Err(ClaimError::PerItemTeam);
        }
        let run = team
            .find(task)
            .and_then(|(_, member)| member.runs().last())
            .ok_or(ClaimError::Member)?;
        let round = bind_delivery(team, run.rounds())?;
        let is_part = team.round(&round).is_some_and(|r| r.part().is_some());
        let recorded_pr = if is_part {
            team.delivery_pull_request(number).cloned()
        } else {
            Some(
                team.delivery_pull_request(number)
                    .cloned()
                    .ok_or(agent_core::state::DeliverRoundError::NoTeamPr { number })?,
            )
        };
        let progress = team
            .round(&round)
            .and_then(agent_core::state::Round::item)
            .and_then(|id| team.item(id))
            .ok_or(ClaimError::Member)?;
        let ItemPhase::InProgress { assignee, branch } = progress.phase().clone() else {
            return Err(ClaimError::Member);
        };
        let repo = team.repo().clone();
        let member = self.task_of(team_id, &assignee).ok_or(ClaimError::Member)?;
        let original = team.find(&member).ok_or(ClaimError::Member)?.1;
        let parent_branch = if is_part {
            item_branch(&agent_name(original.bus_agent())?, &member, progress.id())?
        } else {
            branch.clone()
        };
        let derived_part_branch = team
            .round(&round)
            .and_then(agent_core::state::Round::part)
            .map(|part| {
                if branch == parent_branch {
                    format!("{parent_branch}{part}").parse::<BranchName>()
                } else {
                    Ok(branch.clone())
                }
            })
            .transpose()?;
        let git = self.worktree_git(&repo, &member, &assignee)?;
        let item = branch.clone();
        let base = self.base_branch(&repo)?;
        let pulls = self.pulls.clone().ok_or(ClaimError::Disabled)?;
        let github = self.github_for(&pulls, &repo, &git).await?;
        let remote = github.get_pull_request(number).await?;

        check_remote_claim(
            is_part,
            &remote,
            parent_branch.as_str(),
            derived_part_branch.as_ref().map(BranchName::as_str),
            recorded_pr.as_ref(),
            number,
        )?;

        let base_tip = self
            .base_tip(&repo, &git, &base)
            .await
            .map_err(|source| DeliveryGitError::Read {
                read: DeliveryRead::Base,
                source,
            })?;
        let base = Revision::Commit(base_tip);
        let team = self.parts.state.team(team_id).ok_or(ClaimError::Member)?;
        git.verify_delivery_for_team(&item, &remote.head_branch, &base, team)
            .await?;
        verify_published_tip(&git, &item, &base, &remote.head, team).await?;
        if parent_branch != item && remote.head_branch == parent_branch {
            verify_published_tip(&git, &parent_branch, &base, &remote.head, team).await?;
        }

        let pr = if let Some(pr) = recorded_pr.filter(|p| {
            if is_part {
                derived_part_branch.as_ref() == Some(&p.branch)
            } else {
                true
            }
        }) {
            pr
        } else {
            let now = Timestamp::now(&self.parts.clock)?;
            agent_core::state::PullRequest {
                number,
                branch: remote.head_branch,
                opened_at: now,
            }
        };
        let receipt = (remote.state == PullState::Merged).then(|| MergeReceipt {
            pr: pr.clone(),
            head: remote.head,
            commit: remote.merge_commit_sha,
        });
        Ok((round, pr, receipt))
    }

    /// Polls accepted claims independently of the delivering item's current review or fix pass.
    pub(in crate::daemon::owner) async fn poll_deliveries(
        &mut self,
        pulls: &Pulls,
        team: &TeamId,
        look: &mut Look,
    ) -> Result<(), OwnerError> {
        let now = Timestamp::now(&self.parts.clock)?;
        let waiting: Vec<_> = self
            .parts
            .state
            .team(team)
            .into_iter()
            .flat_map(agent_core::state::Team::delivery_waits)
            .filter_map(|round| round.delivered_by().map(|pr| (round.id().clone(), pr.clone())))
            .filter(|(round, _)| {
                self.watch
                    .delivery_polled
                    .get(round)
                    .is_none_or(|last| last.as_utc().saturating_add(super::merges::POLL_EVERY) <= now.as_utc())
            })
            .collect();
        for (round, pr) in waiting {
            let number = pr.number;
            self.watch.delivery_polled.insert(round.clone(), now);
            let lead = self.lead_of(team)?;
            let observed = async {
                let git = self.worktree_git(&lead.repo, &lead.task, &lead.agent)?;
                let github = self.github_for(pulls, &lead.repo, &git).await?;
                Ok::<_, ClaimError>(github.get_pull_request(number).await?)
            }
            .await;
            match observed {
                Ok(remote) => {
                    let observation = match remote.state {
                        PullState::Merged => DeliveryObservation::Merged,
                        PullState::Open => DeliveryObservation::Open,
                        PullState::Closed => DeliveryObservation::Closed,
                    };
                    let found = self
                        .parts
                        .state
                        .team(team)
                        .ok_or_else(|| OwnerError::LostTeam { team: team.clone() })?;
                    match delivery_action(found, &round, observation) {
                        DeliveryAction::Complete => {
                            let receipt = MergeReceipt {
                                pr,
                                head: remote.head,
                                commit: remote.merge_commit_sha,
                            };
                            self.finish_delivery(team, &round, now, look, Some(&receipt))?;
                            tracing::info!(event = LogEvent::RoundChanged.as_str(), %team, %round, pr = %number,
                                change = "delivery_merged", "a delivered item completed at its PR merge");
                        }
                        DeliveryAction::Return => {
                            let was_open = found.round(&round).is_some_and(agent_core::state::Round::is_open);
                            let item = found.round(&round).and_then(agent_core::state::Round::item);
                            self.parts
                                .state
                                .team_mut(team)
                                .ok_or_else(|| OwnerError::LostTeam { team: team.clone() })?
                                .end_delivery(&round, now)
                                .map_err(DeliveryDaemonError::from)?;
                            // Persist the observation before notification: a later reopening cannot revive the claim.
                            self.save().await?;
                            if was_open {
                                self.record_event_at(
                                    now,
                                    team,
                                    vec![round.clone()],
                                    HistoryEvent::RoundClosed {
                                        round: round.clone(),
                                        end: RoundEnd::Abandoned,
                                    },
                                );
                                look.events.push(EventKind::RoundClosed {
                                    team: team.clone(),
                                    round: round.clone(),
                                    item,
                                    how: RoundEnd::Abandoned,
                                });
                            }
                            look.changed = true;
                            self.cleanup_round_targets(team, &round);
                            tracing::warn!(event = LogEvent::DeliveryClosed.as_str(), %team, %round, pr = %number,
                                "delivering PR closed without merging; the claim ended");
                        }
                        DeliveryAction::Ignore | DeliveryAction::Wait => {}
                    }
                }
                Err(error) => {
                    // A failed observation proves no merge. Retry this durable claim at the next poll.
                    tracing::warn!(event = LogEvent::RoundChanged.as_str(), %team, %round, pr = %number,
                        change = "delivery_poll_failed", error = %error_chain(&error),
                        "cannot observe delivering PR; item remains waiting");
                }
            }
        }
        self.return_closed_deliveries(team, now, look).await?;
        Ok(())
    }

    /// Completes durable recovery without consulting the old PR again. The latest round is the recovery marker.
    async fn return_closed_deliveries(
        &mut self,
        team: &TeamId,
        now: Timestamp,
        look: &mut Look,
    ) -> Result<(), OwnerError> {
        let found = self
            .parts
            .state
            .team(team)
            .ok_or_else(|| OwnerError::LostTeam { team: team.clone() })?;
        let pending: Vec<_> = found
            .rounds()
            .iter()
            .filter_map(|round| {
                round.delivery_closed_at()?;
                let item = round.item()?;
                if found.round_of(item)?.id() != round.id() {
                    return None;
                }
                let ItemPhase::InProgress { assignee, .. } = found.item(item)?.phase() else {
                    return None;
                };
                let task = self.task_of(team, assignee)?;
                let status = found.find(&task)?.1.status();
                // A stop or a pause retains the obligation; resuming the member makes it actionable.
                if !matches!(status, TaskStatus::Waiting | TaskStatus::Queued) {
                    return None;
                }
                Some((item, task, round.delivered_by()?.number))
            })
            .collect();
        for (item, task, number) in pending {
            let values = Variables::new()
                .with("item", item.to_string())
                .map_err(DeliveryDaemonError::from)?
                .with("pr", number.to_string())
                .map_err(DeliveryDaemonError::from)?;
            let text = self
                .parts
                .team_texts
                .render(TeamPrompt::DeliveryClosed, &values)
                .map_err(DeliveryDaemonError::from)?;
            let lead = self.lead_of(team)?;
            let from = "agentbus".parse()?;
            let to = Recipient::Member {
                agent: lead.agent,
                team: team.clone(),
            };
            // Sending first prevents a lost notice; a crash before saving may repeat this explanation.
            if let Err(error) = self.parts.bus.send(&from, &to, &Outgoing::Chat { text }).await {
                // The saved closure retains the unsent notice and unopened round for the next poll.
                tracing::warn!(event = LogEvent::BusDown.as_str(), %team, %task, pr = %number,
                    error = %error_chain(&error), "cannot notify the lead of the closed delivery; recovery will retry");
                continue;
            }
            self.open_round(team, Some(item), now, look)?;
            self.release(&task, Why::Assigned(item), look)?;
            // Save the fresh round and queued member together, before the scheduler can start it.
            self.save().await?;
        }
        Ok(())
    }

    /// Closes checked delivery state and records the same lifecycle events as an ordinary merge.
    pub(in crate::daemon::owner) fn finish_delivery(
        &mut self,
        team: &TeamId,
        round: &RoundId,
        now: Timestamp,
        look: &mut Look,
        receipt: Option<&MergeReceipt>,
    ) -> Result<(), OwnerError> {
        let found = self
            .parts
            .state
            .team(team)
            .ok_or_else(|| OwnerError::LostTeam { team: team.clone() })?;
        let item = found
            .round(round)
            .and_then(agent_core::state::Round::item)
            .ok_or_else(|| OwnerError::LostTeam { team: team.clone() })?;
        // A stop abandoned the round while the claim waited: its end was recorded then and is not recorded again.
        let was_open = found.round(round).is_some_and(agent_core::state::Round::is_open);
        self.parts
            .state
            .team_mut(team)
            .ok_or_else(|| OwnerError::LostTeam { team: team.clone() })?
            .complete_delivery_with(round, now, receipt)
            .map_err(DeliveryDaemonError::from)?;
        let status = self
            .parts
            .state
            .team(team)
            .and_then(|team| team.item(item))
            .ok_or_else(|| OwnerError::LostItem {
                team: team.clone(),
                item,
            })?
            .status();
        if was_open {
            self.record_event_at(
                now,
                team,
                vec![round.clone()],
                HistoryEvent::RoundClosed {
                    round: round.clone(),
                    end: RoundEnd::Merged,
                },
            );
            look.events.push(EventKind::RoundClosed {
                team: team.clone(),
                round: round.clone(),
                item: Some(item),
                how: RoundEnd::Merged,
            });
        }
        look.events.push(EventKind::ItemStatus {
            team: team.clone(),
            item,
            round: round.clone(),
            status,
        });
        look.changed = true;
        self.merged_unpruned.push((team.clone(), round.clone()));
        self.cleanup_round_targets(team, round);
        Ok(())
    }
}

/// Rejects unpublished additions to the local PR branch, using GitHub's actual head as the evidence.
async fn verify_published_tip(
    git: &agent_runtime::git::Git,
    item: &BranchName,
    base: &Revision,
    head: &agent_core::state::CommitId,
    team: &agent_core::state::Team,
) -> Result<(), DeliveryGitError> {
    let tip = git
        .rev_parse(&Revision::Branch(item.clone()))
        .await
        .map_err(|source| DeliveryGitError::Read {
            read: DeliveryRead::Item,
            source,
        })?;
    let tip = Revision::Commit(tip);
    if git
        .is_merged(&tip, base, team)
        .await
        .map_err(|source| DeliveryGitError::Read {
            read: DeliveryRead::Base,
            source,
        })?
        || git
            .is_ancestor(&tip, &Revision::Commit(head.clone()))
            .await
            .map_err(|source| DeliveryGitError::Read {
                read: DeliveryRead::PullRequest,
                source,
            })?
    {
        Ok(())
    } else {
        Err(DeliveryGitError::OwnCommits)
    }
}

fn check_remote_claim(
    is_part: bool,
    remote: &agent_runtime::github::RemotePullRequest,
    task_branch: &str,
    part_branch: Option<&str>,
    recorded_pr: Option<&agent_core::state::PullRequest>,
    number: PrNumber,
) -> Result<(), ClaimError> {
    if is_part {
        let same_repo = remote.origin == agent_runtime::github::Origin::SameRepository;
        let pr_branch = remote.head_branch.as_str();
        let observation = match remote.state {
            PullState::Open => DeliveryObservation::Open,
            PullState::Closed => DeliveryObservation::Closed,
            PullState::Merged => DeliveryObservation::Merged,
        };

        let verdict = evaluate_delivery_report(DeliveryReportFacts {
            same_repo,
            pr_branch,
            task_branch,
            part_branch,
            state: observation,
        });

        match verdict {
            DeliveryVerdict::Accepted => Ok(()),
            DeliveryVerdict::RefusedForeignRepository => Err(ClaimError::ForeignRepository),
            DeliveryVerdict::RefusedForeignBranch => Err(ClaimError::ForeignBranch),
            DeliveryVerdict::RefusedOpen => Err(ClaimError::Unmerged),
            DeliveryVerdict::RefusedClosed => Err(ClaimError::Closed),
        }
    } else {
        let pr = recorded_pr.ok_or(agent_core::state::DeliverRoundError::NoTeamPr { number })?;
        if remote.head_branch != pr.branch {
            return Err(ClaimError::Branch);
        }
        if remote.state == PullState::Closed {
            return Err(ClaimError::Closed);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
