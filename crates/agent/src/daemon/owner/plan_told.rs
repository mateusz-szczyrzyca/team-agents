//! A member or coordinator whose plan does not read is told so on the bus at the first checkpoint that finds it, and
//! again only when the text of the plan changes and still does not read. The harness reads the plan at every
//! checkpoint; without this message the agent would learn of the fault only when it says DONE.
//!
//! What was told is kept in memory: after a restart of the daemon the first unreadable checkpoint tells again, once.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};

use agent_core::ids::TaskId;
use agent_core::log::LogEvent;
use agent_core::prompt::{HarnessPrompt, Variables, VariablesError};
use agent_runtime::agentbus::Outgoing;
use agent_runtime::harness_prompts::RenderTextError;
use agent_runtime::process::error_chain;

use super::{Owner, OwnerError};

/// A digest of the text of a plan file, to tell two texts apart; two equal texts have the same digest within one run of
/// the daemon, which is as long as the digest is kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct PlanTextDigest(u64);

impl PlanTextDigest {
    /// The digest of `text`.
    pub(super) fn of(text: &str) -> Self {
        let mut hasher = std::hash::DefaultHasher::new();
        text.hash(&mut hasher);
        Self(hasher.finish())
    }
}

/// The text of the plan each task was last told did not read.
#[derive(Debug, Default)]
pub(super) struct PlanTold {
    /// The digest of the text last told, by task.
    last: HashMap<TaskId, PlanTextDigest>,
}

impl PlanTold {
    /// Whether `task` was last told about the text with this `digest`.
    pub(super) fn is_told(&self, task: &TaskId, digest: PlanTextDigest) -> bool {
        self.last.get(task) == Some(&digest)
    }

    /// Notes that `task` was told about the text with this `digest`.
    pub(super) fn remember(&mut self, task: &TaskId, digest: PlanTextDigest) {
        self.last.insert(task.clone(), digest);
    }

    /// Drops the record of `task`: its plan reads, or there is none, and a later text that does not read is told anew.
    pub(super) fn forget(&mut self, task: &TaskId) {
        self.last.remove(task);
    }

    /// Drops the records of `tasks`, which leave the state with their team.
    pub(super) fn forget_tasks(&mut self, tasks: &[TaskId]) {
        self.last.retain(|task, _| !tasks.contains(task));
    }
}

/// Why the message about an unreadable plan did not go out.
#[derive(Debug, thiserror::Error)]
enum TellError {
    /// The values of the text are refused.
    #[error("the values of the text about an unreadable plan are refused")]
    Values {
        /// What refused them.
        source: VariablesError,
    },
    /// The loader of the texts cannot render it.
    #[error("the text about an unreadable plan cannot be rendered")]
    Render {
        /// What the loader refused.
        source: RenderTextError,
    },
    /// The task has no recipient on the bus.
    #[error("the task has no recipient on the bus")]
    Recipient {
        /// Why the task has none.
        source: OwnerError,
    },
    /// The bus refused the message.
    #[error("the message cannot be put on the bus")]
    Bus {
        /// What the bus said.
        source: OwnerError,
    },
}

impl Owner {
    /// Tells the agent of `task` on the bus that its plan does not read, unless it was told about this very text
    /// (`digest`) or the task has no bus team (a solo task is told when it says DONE). `error` is the parser's message
    /// with its line. A message that cannot be sent is logged as `checkpoint_failed` and tried again at the next
    /// checkpoint, as the text is not noted as told.
    pub(super) async fn tell_plan_unreadable(&mut self, task: &TaskId, digest: PlanTextDigest, error: &str) {
        if self.checkpoints.plan_told.is_told(task, digest) || !self.has_bus_team(task) {
            return;
        }
        if let Err(cause) = self.put_plan_unreadable(task, error).await {
            tracing::warn!(
                event = LogEvent::CheckpointFailed.as_str(),
                task = %task,
                step = "plan_unreadable_now",
                error = %error_chain(&cause),
                "the agent could not be told that its plan does not read: the next checkpoint tries again"
            );
            return;
        }
        self.checkpoints.plan_told.remember(task, digest);
        tracing::warn!(
            event = LogEvent::PlanUnreadableTold.as_str(),
            task = %task,
            error = %error,
            "a plan that does not read was told to its agent on the bus"
        );
    }

    /// Whether `task` belongs to a team with a coordinator, which is a team of the bus.
    fn has_bus_team(&self, task: &TaskId) -> bool {
        self.parts
            .state
            .find_task(task)
            .is_some_and(|found| found.team.crew().coordinator().is_some())
    }

    /// Puts the message about the unreadable plan on the bus for the agent of `task`.
    async fn put_plan_unreadable(&self, task: &TaskId, error: &str) -> Result<(), TellError> {
        let values = Variables::new()
            .with("error", error)
            .map_err(|source| TellError::Values { source })?;
        let text = self
            .parts
            .texts
            .render(HarnessPrompt::PlanUnreadableNow, &values)
            .map_err(|source| TellError::Render { source })?;
        let recipient = self
            .recipient_of(task)
            .map_err(|source| TellError::Recipient { source })?;
        self.send_from_harness(&recipient, &Outgoing::Chat { text })
            .await
            .map_err(|source| TellError::Bus { source })
    }
}

#[cfg(test)]
mod tests;
