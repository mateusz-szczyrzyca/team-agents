//! `Owner::add_request`: adds a free agent to the team of an open round, as a new member with its own task.

use agent_core::config::AbsolutePath;
use agent_core::config::RepoName;
use agent_core::ids::{AgentName, BranchName, TaskId, TeamId};
use agent_core::kinds::Tier;
use agent_core::log::LogEvent;
use agent_core::protocol::{AddRefusal, AddRequest, Failure, FailureKind, Reply};
use agent_core::state::{Member, Participant, Team, Timestamp};
use agent_core::status::TaskStatus;
use agent_runtime::agentbus::{BusTier, MemberState, NewMember};
use agent_runtime::git::{CommitIdentity, DeleteMode, Git, RemoveMode, Revision, WorktreeBranch};
use agent_runtime::history::log_decision;
use agent_runtime::process::error_chain;

use super::removal::absolute;
use super::round_state::is_stopped;
use super::{Owner, OwnerError};
use crate::daemon::team::{cli_of, task_branch};

/// The failure of an add request that a step could not carry out, with the cause in its message.
fn failed(message: String) -> Failure {
    Failure {
        kind: FailureKind::Internal,
        message,
    }
}

/// The name of a participant as an agent name: the lead of a team is named in its reply.
fn lead_name(participant: &Participant) -> AgentName {
    match participant {
        Participant::Normal(name) | Participant::Worker(name) => name.clone(),
        Participant::Investigator(name) => AgentName::from(name),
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
            None => {
                return Err(AddRefusal::UnknownAgent { agent: agent.clone() });
            }
            Some(Tier::Worker) => {
                return Err(AddRefusal::Worker { agent: agent.clone() });
            }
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

    /// Handles `agent add`: checks the request, makes the worktree and the branch of the new task, tells the bus, adds
    /// the member to the crew, records the decision and the log event, and assigns the team's ready items.
    ///
    /// # Errors
    /// [`OwnerError`] when the state cannot be saved or the team is lost.
    pub(super) async fn add_request(&mut self, request: AddRequest) -> Result<Result<Reply, Failure>, OwnerError> {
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
            (team.repo().clone(), lead.task().clone(), lead_name(lead.agent()))
        };
        let made = match self.make_member_workspace(&team_id, &agent, &repo, &lead_task).await? {
            Ok(made) => made,
            Err(failure) => return Ok(Err(failure)),
        };
        let task = made.task.clone();
        let member = match waiting_member(made.task.clone(), made.participant.clone()) {
            Ok(member) => member,
            Err(failure) => {
                remove_workspace(&made.git, &made.worktree, &made.branch).await;
                return Ok(Err(failure));
            }
        };
        // The crew is grown on a copy first: a member the crew refuses never reaches the bus.
        {
            let team = self
                .parts
                .state
                .team(&team_id)
                .ok_or_else(|| OwnerError::LostTeam { team: team_id.clone() })?;
            let mut checked = team.crew().clone();
            if let Err(error) = checked.add_member(member.clone()) {
                remove_workspace(&made.git, &made.worktree, &made.branch).await;
                return Ok(Err(failed(format!("{agent} cannot join {team_id}: {error}"))));
            }
        }
        if let Err(error) = self.parts.bus.team_add(&team_id, &agent, &made.bus_member).await {
            remove_workspace(&made.git, &made.worktree, &made.branch).await;
            return Ok(Err(failed(format!(
                "the bus did not add {agent} to {team_id}: {}",
                error_chain(&error)
            ))));
        }
        // The crew check above ran on the same crew, so the grow cannot be refused now; a refusal is still reported.
        let grown = {
            let Some(mut team) = self.parts.state.team_mut(&team_id) else {
                return Err(OwnerError::LostTeam { team: team_id.clone() });
            };
            match team.add_member(member) {
                Ok(grown) => grown,
                Err(error) => return Ok(Err(failed(format!("{agent} cannot join {team_id}: {error}")))),
            }
        };
        self.save().await?;
        log_decision(
            "member_added",
            &format!("round={}, agent={agent}", request.round),
            &format!("task={task}, became_coordinator={}", grown.became_coordinator),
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
        self.publish_summary(now, &team_id);
        self.look_after(&team_id).await?;

        Ok(Ok(Reply::Added {
            team: team_id,
            task,
            round: request.round,
            became_coordinator: grown.became_coordinator,
            lead,
        }))
    }
    /// Makes the worktree and the branch of the new member's task, from the base branch of the repository. The bus is
    /// not told here: the caller tells it once the crew accepts the member, and removes the workspace if it refuses.
    ///
    /// # Errors
    /// [`OwnerError`] when a generated ID cannot be made.
    async fn make_member_workspace(
        &mut self,
        team_id: &TeamId,
        agent: &AgentName,
        repo: &RepoName,
        lead_task: &TaskId,
    ) -> Result<Result<MadeWorkspace, Failure>, OwnerError> {
        let task = TaskId::generate(&self.parts.clock, &mut self.parts.rng)?;
        let Some(participant) = self.participant_of(agent) else {
            return Ok(Err(failed(format!("{agent} has no tier in agents.toml"))));
        };
        let Some(base) = self
            .parts
            .settings
            .config
            .repo(repo)
            .map(|config| config.base_branch.clone())
        else {
            return Ok(Err(failed(format!("the repository {repo} is not in agents.toml"))));
        };
        let branch = match task_branch(agent, &task) {
            Ok(branch) => branch,
            Err(error) => return Ok(Err(failed(format!("no branch for task {task}: {error}")))),
        };
        let provider = cli_of(&self.parts.settings.config, &participant).map(|cli| cli.to_string());
        let provider = match provider {
            Ok(provider) => provider,
            Err(error) => return Ok(Err(failed(format!("{agent} has no provider: {error}")))),
        };
        let worktree = match absolute(&self.parts.store.home().worktree_dir(repo, &task)) {
            Ok(path) => path,
            Err(failure) => return Ok(Err(failure)),
        };
        let lead_checkout = match absolute(&self.parts.store.home().worktree_dir(repo, lead_task)) {
            Ok(path) => path,
            Err(failure) => return Ok(Err(failure)),
        };
        let git = Git::new(
            lead_checkout,
            CommitIdentity::for_agent(self.parts.settings.config.git(), agent),
        );
        let new_branch = WorktreeBranch::New {
            branch: branch.clone(),
            start: Revision::Branch(base),
        };
        if let Err(error) = git.worktree_add(&worktree, &new_branch).await {
            return Ok(Err(failed(format!(
                "cannot make the worktree of {agent} in {team_id}: {}",
                error_chain(&error)
            ))));
        }
        let bus_member = NewMember {
            task: task.clone(),
            branch: branch.clone(),
            worktree: worktree.clone(),
            tier: BusTier::Normal,
            state: MemberState::Active,
            provider: Some(provider),
        };
        Ok(Ok(MadeWorkspace {
            task,
            participant,
            git,
            worktree,
            branch,
            bus_member,
        }))
    }
}

/// The worktree and the branch of a member that is about to join a team, with what the bus is told about it.
struct MadeWorkspace {
    /// The new task of the member.
    task: TaskId,
    /// The member's place in the crew, from its tier.
    participant: Participant,
    /// The checkout that made the worktree; it removes the worktree and the branch again if the member does not join.
    git: Git,
    /// The worktree of the task.
    worktree: AbsolutePath,
    /// The branch of the task, made from the base branch of the repository.
    branch: BranchName,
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
    Ok(member)
}

/// Removes the worktree and the branch made for a member that the bus refused: what cannot be removed is logged and
/// left for the human, since the refusal is what the caller reports.
async fn remove_workspace(git: &Git, worktree: &AbsolutePath, branch: &BranchName) {
    if let Err(error) = git.worktree_remove(worktree, RemoveMode::Force).await {
        tracing::warn!(
            event = LogEvent::GitCallFailed.as_str(),
            error = %error_chain(&error),
            "a worktree of a refused member cannot be removed"
        );
    }
    if let Err(error) = git.branch_delete(branch, DeleteMode::Force).await {
        tracing::warn!(
            event = LogEvent::GitCallFailed.as_str(),
            error = %error_chain(&error),
            "a branch of a refused member cannot be removed"
        );
    }
}
