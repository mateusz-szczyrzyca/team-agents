//! Gives the log of a failed gate that ended after its member's run to a worker to read. The worker reports the failing
//! tests and checks as a request; the member is told to wait for that report instead of reading the whole log. When
//! the bus refuses the request, the member gets the usual text at once: a refusal never keeps it asleep.

use agent_core::config::{AbsolutePath, Program, RepoName};
use agent_core::ids::{AgentName, TaskId, TeamId};
use agent_core::kinds::Role;
use agent_core::log::LogEvent;
use agent_core::prompt::{TeamPrompt, Variables};
use agent_core::state::GateResult;
use agent_core::status::TaskStatus;
use agent_runtime::agentbus::{AgentBus, AgentBusError, Delegation, RequestId};
use agent_runtime::git::{Git, GitError};
use agent_runtime::process::error_chain;

use super::super::worker_steps::path_text;
use super::super::{Outbound, Owner, OwnerError};
use crate::daemon::team::BusJob;

/// The member whose failed gate a worker reads, kept until the bus has answered the request.
#[derive(Debug)]
pub(in crate::daemon::owner) struct TriageMember {
    /// The member's task, which owns the gate.
    pub(super) task: TaskId,
    /// The team the member belongs to: the message goes on its bus.
    pub(super) team: TeamId,
    /// The member, which is woken with the answer.
    pub(super) to: AgentName,
    /// The commit the gate ran at, as the message names it.
    pub(super) head: String,
    /// The gate's log, as the message names it.
    pub(super) log: String,
}

/// Why a failed gate's log was not given to a worker.
#[derive(Debug, thiserror::Error)]
pub(in crate::daemon::owner) enum TriageRefusal {
    /// The worktree has no branch checked out, so a worker has no branch to start from.
    #[error("the worktree has no branch checked out")]
    NoBranch,
    /// The branch of the worktree cannot be read.
    #[error("cannot read the branch of the worktree")]
    Branch(#[source] GitError),
    /// The bus refused the request or failed.
    #[error("the bus did not take the request")]
    Bus(#[source] AgentBusError),
    /// The task that made the request stopped before it answered.
    #[error("the request task stopped before it answered")]
    Task(#[source] tokio::task::JoinError),
}

/// Everything the background request needs: it runs outside the owner loop, so it owns its inputs.
struct TriageRequest {
    /// The git handle of the member's task, for the branch of its worktree.
    git: Git,
    /// The bus of the home.
    bus: AgentBus,
    /// The worker agents the request may be given to, in configuration order.
    workers: Vec<AgentName>,
    /// The member's team, whose bus the request is made on.
    team: TeamId,
    /// The member that asks.
    requester: AgentName,
    /// The member's task.
    task: TaskId,
    /// The member's repository.
    repo: RepoName,
    /// The member's worktree, which the worker may read.
    worktree: AbsolutePath,
    /// The program that dispatches the worker.
    dispatcher: Program,
    /// The text of the request: what the worker reads and reports.
    text: String,
}

/// Makes the request of a gate triage on the bus and returns its number, or why the bus did not take it.
async fn ask_triage(request: TriageRequest) -> Result<RequestId, TriageRefusal> {
    let Some(branch) = request.git.current_branch().await.map_err(TriageRefusal::Branch)? else {
        return Err(TriageRefusal::NoBranch);
    };
    let delegation = Delegation {
        step: None,
        team: request.team,
        requester: request.requester,
        task: request.task,
        repo: request.repo,
        branch,
        worktree: request.worktree,
        dispatcher: request.dispatcher,
        request: request.text,
        context: String::new(),
    };
    request
        .bus
        .delegate_with_workers(&delegation, &request.workers)
        .await
        .map_err(TriageRefusal::Bus)
}

impl Owner {
    /// Starts asking a worker to read the log of the failed `gate` that `member` waits for. The answer comes back through
    /// [`Owner::gate_triage_done`]; nothing is queued for the member here.
    pub(super) fn start_gate_triage(
        &mut self,
        member: TriageMember,
        repo: &RepoName,
        gate: &GateResult,
    ) -> Result<(), OwnerError> {
        let worktree_path = self.parts.store.home().worktree_dir(repo, &member.task);
        let worktree: AbsolutePath = path_text(&worktree_path)?.parse()?;
        let text = self.parts.team_texts.render(
            TeamPrompt::GateTriageRequest,
            &Variables::new()
                .with("task", member.task.as_str())?
                .with("head", gate.head.as_str())?
                .with("log", gate.log.as_path().display().to_string())?,
        )?;
        let directory = self.parts.engine.agent_binary_dir();
        let dispatcher: Program = path_text(&directory.as_path().join("agent"))?.parse()?;
        let request = TriageRequest {
            git: self.task_git_for(&member.task, &worktree, &member.to),
            bus: self.parts.bus.clone(),
            workers: self.parts.settings.config.worker_agents().to_vec(),
            team: member.team.clone(),
            requester: member.to.clone(),
            task: member.task.clone(),
            repo: repo.clone(),
            worktree,
            dispatcher,
            text,
        };
        let handle = self.gate_triages.spawn(ask_triage(request));
        self.gate_triage_members.insert(handle.id(), member);
        Ok(())
    }

    /// Handles the answer of a gate triage: the member is told to wait for the worker's report, or, when the request
    /// was refused, is woken with the usual text of a failed gate.
    pub(in crate::daemon::owner) fn gate_triage_done(
        &mut self,
        joined: Result<(tokio::task::Id, Result<RequestId, TriageRefusal>), tokio::task::JoinError>,
    ) -> Result<(), OwnerError> {
        let (id, asked) = match joined {
            Ok(pair) => pair,
            Err(error) => (error.id(), Err(TriageRefusal::Task(error))),
        };
        let Some(member) = self.gate_triage_members.remove(&id) else {
            // The handle was not started by this owner: nothing waits for it, so nothing is sent. Logged, because
            // the answer is then lost without a trace otherwise.
            tracing::warn!(
                event = LogEvent::GateTriageNotAsked.as_str(),
                error = %format!("no member waits for gate triage task {id}"),
                "a gate triage answer has no member to wake: nothing is sent"
            );
            return Ok(());
        };
        if !self.gate_triage_still_wanted(&member.task) {
            return Ok(());
        }
        let text = match asked {
            Ok(request) => {
                tracing::info!(
                    event = LogEvent::GateTriageAsked.as_str(),
                    task = %member.task,
                    request = %request,
                    head = %member.head,
                    log = %member.log,
                    "a worker reads the log of the failed gate"
                );
                self.parts.team_texts.render(
                    TeamPrompt::GateEndedTriage,
                    &Variables::new()
                        .with("head", member.head.as_str())?
                        .with("log", member.log.as_str())?
                        .with("request", request.number().to_string())?,
                )?
            }
            Err(refusal) => {
                tracing::warn!(
                    event = LogEvent::GateTriageNotAsked.as_str(),
                    task = %member.task,
                    head = %member.head,
                    error = %error_chain(&refusal),
                    "a failed gate was not given to a worker: the holder is woken with the usual text"
                );
                self.parts.team_texts.render(
                    TeamPrompt::GateEndedAfterRun,
                    &Variables::new()
                        .with("outcome", "failed")?
                        .with("head", member.head.as_str())?
                        .with("log", member.log.as_str())?,
                )?
            }
        };
        self.outbox.push_back(Outbound {
            team: member.team.clone(),
            job: BusJob::Chat {
                to: member.to.clone(),
                text,
            },
        });
        self.look_at(&member.team);
        Ok(())
    }

    /// Tells whether the member of `task` still needs the wake of a finished gate. The bus answer can take a while,
    /// so this is checked again when it arrives, with the same conditions as `wake_after_gate`.
    fn gate_triage_still_wanted(&self, task: &TaskId) -> bool {
        let Some(found) = self.parts.state.find_task(task) else {
            return false;
        };
        if !matches!(found.role, Role::Coordinator | Role::Member) {
            return false;
        }
        if self.cancels.contains_key(task) || found.member.open_question().is_some() {
            return false;
        }
        !matches!(
            found.member.status(),
            TaskStatus::Running | TaskStatus::Questions | TaskStatus::Stopped | TaskStatus::Paused
        )
    }
}

#[cfg(test)]
pub(in crate::daemon::owner) mod tests;
