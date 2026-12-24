//! `Owner::add_request`: adds a free agent to the team of an open round, as a new member with its own task.

use agent_core::config::{AbsolutePath, RepoName};
use agent_core::decide::control::DecidedBy;
use agent_core::ids::{AgentName, BranchName, TaskId, TeamId};
use agent_core::kinds::Tier;
use agent_core::log::LogEvent;
use agent_core::prompt::{TeamPrompt, Variables};
use agent_core::protocol::{AddRefusal, AddRequest, Failure, FailureKind, Reply};
use agent_core::state::{Member, Participant, Team, Timestamp};
use agent_core::status::TaskStatus;
use agent_runtime::agentbus::{BusTier, MemberState, NewMember};
#[cfg(test)]
use agent_runtime::git::CommitIdentity;
use agent_runtime::git::{DeleteMode, Git, RemoveMode, Revision, WorktreeBranch};
use agent_runtime::history::log_decision;
use agent_runtime::process::error_chain;

use super::removal::absolute;
use super::round_state::is_stopped;
use super::{Owner, OwnerError};
use crate::daemon::team::{BusJob, Workspace, bus_team, cli_of, task_branch};

/// The failure of an add request that a step could not carry out, with the cause in its message.
fn failed(message: String) -> Failure {
    Failure {
        kind: FailureKind::Internal,
        message,
    }
}

/// Whether the team is paused: it is not stopped, and every task of its crew that is not done is paused.
fn is_paused(team: &Team) -> bool {
    !is_stopped(team)
        && team
            .crew()
            .roster()
            .into_iter()
            .all(|(_, member)| matches!(member.status(), TaskStatus::Done | TaskStatus::Paused))
}

impl Owner {
    /// The first refusal of `agent add` that applies to `request`, in the order of the refusal lines, or the team the
    /// agent joins.
    fn check_add_refusal(&self, request: &AddRequest, now: Timestamp) -> Result<TeamId, AddRefusal> {
        let Some((team, round)) = self.parts.state.find_round(&request.round) else {
            return Err(AddRefusal::UnknownRound {
                round: request.round.clone(),
            });
        };
        let team_id = team.id().clone();
        if !round.is_open() || self.closed.contains(&team_id) {
            return Err(AddRefusal::RoundClosed {
                round: request.round.clone(),
            });
        }
        if is_stopped(team) {
            return Err(AddRefusal::TeamStopped { team: team_id });
        }
        if is_paused(team) {
            return Err(AddRefusal::TeamPaused { team: team_id });
        }
        let agent = &request.agent;
        match self.tier_of(agent) {
            None => return Err(AddRefusal::UnknownAgent { agent: agent.clone() }),
            Some(Tier::Worker) => return Err(AddRefusal::Worker { agent: agent.clone() }),
            Some(Tier::Normal | Tier::Investigator) => {}
        }
        let in_team = team
            .crew()
            .roster()
            .into_iter()
            .map(|(_, member)| member)
            .chain(team.reviewers())
            .find(|member| member.agent().name() == agent.as_str())
            .map(|member| member.task().clone());
        if let Some(task) = in_team {
            return Err(AddRefusal::InTeam {
                agent: agent.clone(),
                team: team_id,
                task,
            });
        }
        let held = self
            .parts
            .state
            .teams()
            .iter()
            .filter(|other| other.id() != &team_id && !self.closed.contains(other.id()))
            .find_map(|other| {
                other
                    .crew()
                    .roster()
                    .into_iter()
                    .map(|(_, member)| member)
                    .find(|member| member.agent().name() == agent.as_str() && member.status() != TaskStatus::Done)
                    .map(|member| (other.id().clone(), member.task().clone()))
            });
        if let Some((other, task)) = held {
            return Err(AddRefusal::InOtherTeam {
                agent: agent.clone(),
                task,
                team: other,
            });
        }
        if let Some(task) = self.running_task_of(agent) {
            return Err(AddRefusal::InRun {
                agent: agent.clone(),
                task,
            });
        }
        if self.unavailable_agents_at(now).contains(agent) {
            return Err(AddRefusal::Unavailable { agent: agent.clone() });
        }
        Ok(team_id)
    }

    /// Handles `agent add`: checks the request, makes the worktree and the branch of the new task, adds the member to
    /// the crew, tells the bus, records the decision and the log event, and assigns the team's ready items.
    ///
    /// # Errors
    /// [`OwnerError`] when the state cannot be saved or the team is lost.
    pub(super) async fn add_request(
        &mut self,
        request: AddRequest,
        _decided_by: DecidedBy,
    ) -> Result<Result<Reply, Failure>, OwnerError> {
        let now = Timestamp::now(&self.parts.clock)?;
        let team_id = match self.check_add_refusal(&request, now) {
            Ok(team_id) => team_id,
            Err(refusal) => return Ok(Err(refusal.into())),
        };
        let agent = request.agent.clone();
        let (repo, lead_task, lead) = {
            let team = self
                .parts
                .state
                .team(&team_id)
                .ok_or_else(|| OwnerError::LostTeam { team: team_id.clone() })?;
            let Some((_, lead)) = team.crew().roster().into_iter().next() else {
                return Ok(Err(failed(format!(
                    "{team_id} has no member to take the agent's place"
                ))));
            };
            (team.repo().clone(), lead.task().clone(), lead.agent().agent_name())
        };
        let task = TaskId::generate(&self.parts.clock, &mut self.parts.rng)?;
        let made = match self
            .make_member_workspace(&team_id, &agent, &repo, &lead_task, task.clone())
            .await
        {
            Ok(made) => made,
            Err(failure) => return Ok(Err(failure)),
        };
        // The state before the member joins: a bus refusal puts it back, so the crew, its records and the worktree stay
        // as they were. The crew refuses a member it cannot take before anything is changed.
        let before = self.parts.state.clone();
        let grown = {
            let Some(mut team) = self.parts.state.team_mut(&team_id) else {
                return Err(OwnerError::LostTeam { team: team_id.clone() });
            };
            match team.add_member(made.member.clone()) {
                Ok(grown) => grown,
                Err(error) => {
                    return Ok(Err(rolled_back(
                        &made,
                        format!("{agent} cannot join {team_id}: {error}"),
                    )
                    .await));
                }
            }
        };
        let bus_result = if grown.became_coordinator {
            self.create_grown_bus_team(&team_id, &made).await
        } else {
            self.parts
                .bus
                .team_add(&team_id, &agent, &made.bus_member)
                .await
                .map_err(|error| {
                    failed(format!(
                        "the bus did not add {agent} to {team_id}: {}",
                        error_chain(&error)
                    ))
                })
        };
        if let Err(failure) = bus_result {
            self.parts.state = before;
            return Ok(Err(rolled_back(&made, failure.message).await));
        }
        if let Err(error) = self.save().await {
            if grown.became_coordinator
                && let Err(cleanup) = self.parts.bus.team_done(&team_id).await
            {
                tracing::warn!(
                    event = LogEvent::BusDown.as_str(),
                    team = %team_id,
                    error = %error_chain(&cleanup),
                    "cannot end bus team after save failure"
                );
            }
            return Err(error);
        }
        if grown.became_coordinator {
            self.tell_solo_became_team(&team_id, &lead_task, &made.member)?;
            // The notice stays in the outbox when the bus refuses it: the next look sends it again.
            if let Err(error) = self.flush_outbox().await {
                tracing::warn!(
                    event = LogEvent::BusDown.as_str(),
                    team = %team_id,
                    error = %error_chain(&error),
                    "cannot announce solo team growth on bus; the next look retries it"
                );
            }
        }
        self.announce_member_added(now, &request, &team_id, &task, &agent, grown.became_coordinator);
        self.look_after(&team_id).await?;

        Ok(Ok(Reply::Added {
            team: team_id,
            task,
            round: request.round,
            became_coordinator: grown.became_coordinator,
            lead,
        }))
    }

    /// Records decision, logs team change and updates summary after adding a member.
    fn announce_member_added(
        &self,
        now: Timestamp,
        request: &AddRequest,
        team_id: &TeamId,
        task: &TaskId,
        agent: &AgentName,
        became_coordinator: bool,
    ) {
        log_decision(
            "member_added",
            &format!("round={}, agent={agent}", request.round),
            &format!("task={task}, became_coordinator={became_coordinator}"),
        );
        tracing::info!(
            event = LogEvent::TeamChanged.as_str(),
            change = "member_added",
            team = %team_id,
            task = %task,
            agent = agent.as_str(),
            round = %request.round,
            "a member joined the team"
        );
        self.publish_summary(now, team_id);
    }

    /// Creates the bus team from the grown crew and claims its coordinator, ending the team if the claim fails.
    async fn create_grown_bus_team(&self, team_id: &TeamId, made: &MadeWorkspace) -> Result<(), Failure> {
        let team = self
            .parts
            .state
            .team(team_id)
            .ok_or_else(|| failed(format!("cannot find the grown team {team_id}")))?;
        let coordinator = team
            .crew()
            .coordinator()
            .ok_or_else(|| failed(format!("{team_id} has no coordinator after growing")))?;
        let branch = made
            .git
            .current_branch()
            .await
            .map_err(|error| failed(format!("cannot read the coordinator's branch: {}", error_chain(&error))))?
            .ok_or_else(|| failed(format!("the coordinator of {team_id} has a detached HEAD")))?;
        let workspaces = [
            Workspace {
                task: coordinator.task().clone(),
                agent: coordinator.agent().agent_name(),
                path: absolute(&self.parts.store.home().worktree_dir(team.repo(), coordinator.task()))?,
                branch,
            },
            Workspace {
                task: made.member.task().clone(),
                agent: made.member.agent().agent_name(),
                path: made.bus_member.worktree.clone(),
                branch: made.bus_member.branch.clone(),
            },
        ];
        let on_bus = bus_team(team, &workspaces, &self.parts.settings.config)
            .map_err(|error| failed(format!("cannot form the bus team {team_id}: {}", error_chain(&error))))?
            .ok_or_else(|| failed(format!("{team_id} is still solo after growing")))?;
        self.parts
            .bus
            .team_create(&on_bus)
            .await
            .map_err(|error| failed(format!("cannot create the bus team {team_id}: {}", error_chain(&error))))?;
        if let Err(error) = self
            .parts
            .bus
            .claim_lead(team_id, &coordinator.agent().agent_name())
            .await
        {
            let message = format!("cannot claim the coordinator of {team_id}: {}", error_chain(&error));
            return Err(match self.parts.bus.team_done(team_id).await {
                Ok(()) => failed(message),
                Err(cleanup) => failed(format!("{message}; cannot end the bus team: {}", error_chain(&cleanup))),
            });
        }
        Ok(())
    }

    /// Tells the team once, after saving its crew, that the solo task now coordinates.
    fn tell_solo_became_team(
        &mut self,
        team: &TeamId,
        coordinator: &TaskId,
        member: &Member,
    ) -> Result<(), OwnerError> {
        let values = Variables::new()
            .with("agent", member.agent().name())?
            .with("tier", member.agent().tier().to_string())?
            .with("task", coordinator.to_string())?
            .with("member_task", member.task().to_string())?;
        let text = self.parts.team_texts.render(TeamPrompt::SoloBecameTeam, &values)?;
        self.tell_bus(team, BusJob::SoloBecameTeam { text });
        Ok(())
    }

    /// Makes the waiting member, the worktree and the branch of `task`, from the base branch of `repo`. The bus is not
    /// told here: the caller tells it once the crew accepts the member, and removes the workspace if it refuses.
    async fn make_member_workspace(
        &self,
        team_id: &TeamId,
        agent: &AgentName,
        repo: &RepoName,
        lead_task: &TaskId,
        task: TaskId,
    ) -> Result<MadeWorkspace, Failure> {
        let participant = self
            .participant_of(agent)
            .ok_or_else(|| failed(format!("{agent} has no tier in agents.toml")))?;
        let base = self
            .parts
            .settings
            .config
            .repo(repo)
            .map(|config| config.base_branch.clone())
            .ok_or_else(|| failed(format!("the repository {repo} is not in agents.toml")))?;
        let branch = task_branch(agent, &task).map_err(|e| failed(format!("no branch for task {task}: {e}")))?;
        let provider = cli_of(&self.parts.settings.config, &participant)
            .map_err(|e| failed(format!("{agent} has no provider: {e}")))?
            .to_string();
        let member = waiting_member(task.clone(), participant)?;
        let home = self.parts.store.home();
        let worktree = absolute(&home.worktree_dir(repo, &task))?;
        let lead_checkout = absolute(&home.worktree_dir(repo, lead_task))?;
        let git = self.task_git_for(lead_task, &lead_checkout, agent);
        create_worktree(&git, &worktree, &branch, base).await.map_err(|error| {
            failed(format!(
                "cannot make the worktree of {agent} in {team_id}: {}",
                error.message
            ))
        })?;
        crate::bus_identity::record_created(home, worktree.as_path());
        Ok(MadeWorkspace {
            member,
            git,
            bus_member: NewMember {
                task,
                branch,
                worktree,
                tier: BusTier::Normal,
                state: MemberState::Active,
                provider: Some(provider),
            },
        })
    }
}

/// The waiting member, the checkout that made its worktree, and the record the bus takes for it.
struct MadeWorkspace {
    /// The member waiting for an item.
    member: Member,
    /// The checkout that made the worktree; it removes the worktree and the branch again if the member does not join.
    git: Git,
    /// The record the bus takes for the member.
    bus_member: NewMember,
}

/// The member of a new task, waiting for an item: `Queued -> Running -> Waiting` is the only path the status table
/// allows to `Waiting`. No run starts and nothing of the intermediate status is saved.
fn waiting_member(task: TaskId, participant: Participant) -> Result<Member, Failure> {
    let label = task.clone();
    let mut member = Member::new(task, participant);
    member
        .transition(TaskStatus::Running)
        .and_then(|()| member.transition(TaskStatus::Waiting))
        .map_err(|error| failed(format!("cannot make {label} wait for an item: {error}")))?;
    member.set_idle(Some(agent_core::state::IdleCause::ForAnItem));
    Ok(member)
}

/// Reports failure alongside any incomplete rollback left for the human.
async fn rolled_back(made: &MadeWorkspace, base: String) -> Failure {
    match remove_workspace(made).await {
        Some(cleanup) => failed(format!("{base} ({cleanup})")),
        None => failed(base),
    }
}

/// Removes the worktree and branch for a member that the bus refused, logging failures and reporting incomplete cleanup.
async fn remove_workspace(made: &MadeWorkspace) -> Option<String> {
    let mut failures = Vec::new();
    if let Err(error) = made
        .git
        .worktree_remove(&made.bus_member.worktree, RemoveMode::Force)
        .await
    {
        tracing::warn!(event = LogEvent::GitCallFailed.as_str(), error = %error_chain(&error), "a worktree of a refused member cannot be removed");
        failures.push(format!(
            "worktree {}: {}",
            made.bus_member.worktree.as_path().display(),
            error_chain(&error)
        ));
    }
    if let Err(error) = made.git.branch_delete(&made.bus_member.branch, DeleteMode::Force).await {
        tracing::warn!(event = LogEvent::GitCallFailed.as_str(), error = %error_chain(&error), "a branch of a refused member cannot be removed");
        failures.push(format!("branch {}: {}", made.bus_member.branch, error_chain(&error)));
    }
    (!failures.is_empty()).then(|| format!("cleanup incomplete: {}", failures.join("; ")))
}

/// Creates the member's checkout and branch, removing the branch and reporting any resources left if the attempt fails.
async fn create_worktree(
    git: &Git,
    worktree: &AbsolutePath,
    branch: &BranchName,
    base: BranchName,
) -> Result<(), Failure> {
    let had_branch = git
        .branch_tip(branch)
        .await
        .map_err(|error| failed(error_chain(&error)))?
        .is_some();
    let had_worktree = worktree.as_path().exists();
    if let Err(add_error) = git
        .worktree_add(
            worktree,
            &WorktreeBranch::New {
                branch: branch.clone(),
                start: Revision::Branch(base),
            },
        )
        .await
    {
        let mut cleanup = None;
        if !had_worktree
            && worktree.as_path().exists()
            && let Err(error) = git.worktree_remove(worktree, RemoveMode::Force).await
        {
            tracing::warn!(event = LogEvent::GitCallFailed.as_str(), error = %error_chain(&error), "cannot remove worktree after failed creation");
            cleanup = Some(format!(
                "worktree {}: {}",
                worktree.as_path().display(),
                error_chain(&error)
            ));
        }
        if !had_branch {
            let branch_err = match git.branch_tip(branch).await {
                Ok(Some(_)) => git.branch_delete(branch, DeleteMode::Force).await.err(),
                Ok(None) => None,
                Err(error) => Some(error),
            };
            if let Some(error) = branch_err {
                tracing::warn!(event = LogEvent::GitCallFailed.as_str(), error = %error_chain(&error), "cannot clean up branch after failed creation");
                let branch_err = format!("branch {}: {}", branch, error_chain(&error));
                cleanup = Some(match cleanup {
                    Some(prev) => format!("{prev}; {branch_err}"),
                    None => branch_err,
                });
            }
        }
        let base_msg = error_chain(&add_error);
        let msg = match cleanup {
            Some(err) => format!("{base_msg} (cleanup incomplete: {err})"),
            None => base_msg,
        };
        return Err(failed(msg));
    }
    Ok(())
}

#[cfg(test)]
#[path = "add/tests.rs"]
mod add_tests;
