//! Owner-side dispatch of `agent resource run`: looks up the task and spawns a tracked daemon job.

use std::str::FromStr;

use agent_core::config::{AbsolutePath, SandboxMode};
use agent_core::ids::AgentName;
use agent_core::protocol::{Failure, FailureKind, Reply, ResourceRunRequest};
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
            send_failure(reply, not_found(format!("there is no task {}", request.task)));
            return;
        };
        let wt_path = home.worktree_dir(found.team.repo(), &request.task);
        let worktree = match wt_path
            .to_str()
            .ok_or_else(|| "non-UTF-8 worktree path".to_owned())
            .and_then(|s| AbsolutePath::from_str(s).map_err(|e| e.to_string()))
        {
            Ok(path) => path,
            Err(message) => {
                send_failure(
                    reply,
                    Failure {
                        kind: FailureKind::Internal,
                        message,
                    },
                );
                return;
            }
        };
        let agent = match found.member.agent() {
            Participant::Normal(name) | Participant::Worker(name) => name.clone(),
            Participant::Investigator(name) => AgentName::from(name),
        };
        self.resource_runs.spawn(resource_run::run(Job {
            home_root: home.root().to_path_buf(),
            task_dir: home.task_dir(&request.task),
            resources_dir: home.root().join("resources"),
            base_rules: home.resource_base_rules_file(&request.task),
            sandboxed: self.parts.settings.config.sandbox_mode_of(&agent) != SandboxMode::Off,
            devices: self.resources.devices(&request.name),
            task: request.task,
            name: request.name,
            command: request.command,
            worktree,
            board: std::sync::Arc::clone(&self.resources),
            clock: self.parts.clock.clone(),
            reply,
        }));
    }
}

/// Sends `failure` to `reply`, logging if the caller already disconnected.
fn send_failure(reply: oneshot::Sender<Result<Reply, Failure>>, failure: Failure) {
    if reply.send(Err(failure)).is_err() {
        tracing::debug!("resource run client disconnected before failure");
    }
}
