//! A solo task that ends with `SPLIT: <item>` cannot be answered: it has no bus team and a solo task cannot split. The
//! harness says so in the open: one log record and one notification to the human for each task and item, and the run's
//! end is handled as it was.
//!
//! What was told is kept in memory: after a restart of the daemon a solo task that repeats the line is told about again,
//! once.

use std::collections::BTreeSet;

use agent_core::decide::split::submission::{Submission, judge_submission};
use agent_core::ids::{ItemId, TaskId};
use agent_core::log::LogEvent;
use agent_core::prompt::{HarnessPrompt, Variables, VariablesError};
use agent_runtime::harness_prompts::RenderTextError;
use agent_runtime::process::error_chain;

use super::{Located, Owner, OwnerError};

/// The proposals of solo tasks that the human was told about: a solo task and the item it proposed to split.
#[derive(Debug, Default)]
pub(super) struct SoloSplitsTold {
    /// Each task with each item it proposed to split, once told.
    told: BTreeSet<(TaskId, ItemId)>,
}

impl SoloSplitsTold {
    /// Notes that the human is told of `task` proposing to split `item`; false when it was told already.
    pub(super) fn note(&mut self, task: &TaskId, item: ItemId) -> bool {
        self.told.insert((task.clone(), item))
    }

    /// Whether the human was told of `task` proposing to split `item`.
    #[cfg(test)]
    pub(super) fn is_told(&self, task: &TaskId, item: ItemId) -> bool {
        self.told.contains(&(task.clone(), item))
    }

    /// Drops what was told about `tasks`, which leave the state with their team.
    pub(super) fn forget_tasks(&mut self, tasks: &[TaskId]) {
        self.told.retain(|(task, _)| !tasks.contains(task));
    }
}

/// Why the notification about a solo task's proposal could not be made.
#[derive(Debug, thiserror::Error)]
enum NoticeError {
    /// The values of the text are refused.
    #[error("the values of the text about a solo task's split are refused")]
    Values {
        /// What refused them.
        source: VariablesError,
    },
    /// The loader of the texts cannot render it.
    #[error("the text about a solo task's split cannot be rendered")]
    Render {
        /// What the loader refused.
        source: RenderTextError,
    },
}

impl Owner {
    /// Refuses the proposal of a solo task whose final message `message` reads as one for an item of its list, unless the
    /// human was told of this task and item already. The line of the task's run is never acted on: its own ending stands.
    ///
    /// # Errors
    /// [`OwnerError::LostTeam`] when the team of the task is not in the state.
    pub(super) async fn solo_split_at_end(
        &mut self,
        task: &TaskId,
        located: &Located,
        message: Option<&str>,
    ) -> Result<(), OwnerError> {
        let team = self
            .parts
            .state
            .team(&located.team)
            .ok_or_else(|| OwnerError::LostTeam {
                team: located.team.clone(),
            })?;
        let items: Vec<ItemId> = team.items().iter().map(agent_core::state::ItemProgress::id).collect();
        let Submission::Taken(item) = judge_submission(&items, &BTreeSet::new(), message) else {
            return Ok(());
        };
        if !self.solo_splits.note(task, item) {
            return Ok(());
        }
        tracing::warn!(
            event = LogEvent::SplitRefusedSolo.as_str(),
            task = %task,
            item = %item,
            "a solo task proposed to split an item, which a solo task cannot do: the human is told"
        );
        match self.solo_split_notice(task, item) {
            Ok(text) => {
                let (title, body) = text.split_once('\n').unwrap_or((text.as_str(), ""));
                self.deliver(title.trim(), body.trim(), "solo split notice").await;
            }
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::NotificationFailed.as_str(),
                    task = %task,
                    error = %error_chain(&error),
                    "the human cannot be told that a solo task proposed a split"
                );
            }
        }
        Ok(())
    }

    /// The text of the notification that `task` proposed to split `item`.
    fn solo_split_notice(&self, task: &TaskId, item: ItemId) -> Result<String, NoticeError> {
        let values = Variables::new()
            .with("task", task.to_string())
            .and_then(|values| values.with("item", item.to_string()))
            .map_err(|source| NoticeError::Values { source })?;
        self.parts
            .texts
            .render(HarnessPrompt::NoticeSoloSplit, &values)
            .map_err(|source| NoticeError::Render { source })
    }
}
