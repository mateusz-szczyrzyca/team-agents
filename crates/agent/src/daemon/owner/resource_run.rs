//! Owner-side dispatch of `agent resource run`: looks up the task and spawns a tracked daemon job.

use agent_core::config::SandboxMode;
use agent_core::ids::AgentName;
use agent_core::protocol::{Failure, Reply, ResourceRunRequest};
use agent_core::state::Participant;
use tokio::sync::oneshot;

use super::{Owner, not_found};
use crate::daemon::resource_run::{self, Job};

impl Owner {
    /// Spawns a resource-run job for `request`, answering `reply` when it finishes or is refused.
    pub(super) fn resource_run_request(
        &mut self,
        request: ResourceRunRequest,
        reply: oneshot::Sender<Result<Reply, Failure>>,
    ) {
        let home = self.parts.store.home();
        let Some(found) = self.parts.state.find_task(&request.task) else {
            if reply
                .send(Err(not_found(format!("there is no task {}", request.task))))
                .is_err()
            {
                tracing::debug!("resource run client disconnected before failure");
            }
            return;
        };
        let agent = match found.member.agent() {
            Participant::Normal(name) | Participant::Worker(name) => name.clone(),
            Participant::Investigator(name) => AgentName::from(name),
        };
        let dispatch = tracing::dispatcher::get_default(Clone::clone);
        self.resource_runs.spawn(agent_runtime::history::Scoped::new(
            resource_run::run(Job {
                home: home.clone(),
                sandboxed: self.parts.settings.config.sandbox_mode_of(&agent) != SandboxMode::Off,
                worktree: home.worktree_dir(found.team.repo(), &request.task),
                task: request.task,
                name: request.name,
                command: request.command,
                board: std::sync::Arc::clone(&self.resources),
                clock: self.parts.clock.clone(),
                reply,
            }),
            dispatch,
        ));
    }
}
