//! Writing task-authored worker steps before an item's first CLI starts.

use std::path::PathBuf;

use agent_core::ids::{InvalidItemId, ItemId, RoundId, TaskId};
use agent_core::log::LogEvent;
use agent_core::plan::{PLAN_FILE, seed_plan};
use agent_core::prompt::{HarnessPrompt, Variables};
use agent_core::state::SeededStep;
use agent_runtime::harness_prompts::{HarnessPrompts, RenderTextError};
use agent_runtime::text_file::{ReplaceError, create_new_text_file, replace_text_file};

use super::{Owner, OwnerError, start};

/// Why the initial worker plan could not be written.
#[derive(Debug, thiserror::Error)]
pub(crate) enum SeedPlanError {
    /// A filesystem operation failed while preparing the plan directory.
    #[error("cannot prepare worker plan at {path:?}")]
    Directory {
        /// The plan directory.
        path: PathBuf,
        /// The filesystem failure.
        source: std::io::Error,
    },
    /// The complete text could not be installed atomically.
    #[error(transparent)]
    Write(#[from] ReplaceError),
    /// A worker number could not be represented as a plan step ID.
    #[error("cannot number worker plan step")]
    Number(#[from] InvalidItemId),
    /// The catalog could not render the instructions for the seeded plan.
    #[error("cannot render seeded worker plan instructions")]
    Prompt(#[from] RenderTextError),
}

impl Owner {
    /// Seeds a new item, updates its run instructions and returns the identities written.
    ///
    /// # Errors
    /// Returns [`OwnerError`] if the task disappeared or its plan or instructions cannot be prepared or written.
    pub(super) async fn seed_worker_plan(
        &self,
        task: &TaskId,
        rounds: &[RoundId],
        plan: &mut start::Plan,
    ) -> Result<Vec<SeededStep>, OwnerError> {
        let found = self
            .parts
            .state
            .find_task(task)
            .ok_or_else(|| OwnerError::LostTask { task: task.clone() })?;
        // An item is seeded only once; later split parts and returns keep its own plan.
        let before = found
            .member
            .runs()
            .iter()
            .flat_map(|run| found.team.scopes_of(run.rounds()))
            .collect::<Vec<_>>();
        let now = found.team.scopes_of(rounds);
        let replace_previous = !before.is_empty()
            && !now.is_empty()
            && !before.iter().any(|old| now.iter().any(|scope| old.item == scope.item));
        if !before.is_empty() && !replace_previous {
            return Ok(Vec::new());
        }
        let Some(item) = start::assigned_item(found.team, found.member.agent()) else {
            return Ok(Vec::new());
        };
        let specs = match found.team.task_list().list().worker_steps(item.id) {
            Ok(specs) => specs,
            Err(error) => {
                // Old teams retain their original text: a malformed block must not prevent their runs.
                tracing::warn!(event = LogEvent::WorkerStepsUnread.as_str(), team = %found.team.id(), task = %task,
                    item = %item.id, error = %error, "task-authored worker steps were left as text");
                return Ok(Vec::new());
            }
        };
        if specs.is_empty() {
            return Ok(Vec::new());
        }
        let steps = specs
            .iter()
            .map(|spec| {
                Ok(SeededStep {
                    id: format!("1.{}", spec.number).parse().map_err(SeedPlanError::Number)?,
                    title: spec.title.clone(),
                })
            })
            .collect::<Result<Vec<_>, SeedPlanError>>()?;
        let path = self
            .parts
            .store
            .home()
            .worktree_dir(found.team.repo(), task)
            .join(PLAN_FILE);
        let directory = path
            .parent()
            .ok_or_else(|| SeedPlanError::Write(ReplaceError::NoDirectory { path: path.clone() }))?;
        tokio::fs::create_dir_all(directory)
            .await
            .map_err(|source| SeedPlanError::Directory {
                path: directory.to_owned(),
                source,
            })?;
        let prompt = seeded_prompt(&self.parts.texts, item.id, &plan.job.prompt)?;
        let text = seed_plan(item.id, &item.title, &specs);
        let written = if replace_previous {
            replace_text_file(&path, &text, 0o644).await
        } else {
            create_new_text_file(&path, &text, 0o644).await
        };
        match written {
            Ok(()) => {}
            Err(ReplaceError::Write { source, .. })
                if !replace_previous && source.kind() == std::io::ErrorKind::AlreadyExists =>
            {
                // The task's first run preserves a plan created by its holder, including during preparation.
                return Ok(Vec::new());
            }
            Err(error) => return Err(SeedPlanError::Write(error).into()),
        }
        plan.job.prompt = prompt;
        tracing::info!(event = LogEvent::PlanSeeded.as_str(), team = %found.team.id(), task = %task,
            item = %item.id, steps = steps.len(), "task-authored worker steps seeded the initial plan");
        Ok(steps)
    }
}

/// Renders the instruction change for a plan that will be seeded after prompt composition.
fn seeded_prompt(texts: &HarnessPrompts, item: ItemId, prompt: &str) -> Result<String, OwnerError> {
    let values = Variables::new().with("item_id", item.to_string())?;
    let previous = texts
        .render(HarnessPrompt::PlanNewItem, &values)
        .map_err(SeedPlanError::Prompt)?;
    let seeded = texts
        .render(HarnessPrompt::PlanSeeded, &values)
        .map_err(SeedPlanError::Prompt)?;
    // Later items already have a reset section; the first item needs the seeded notice appended.
    if prompt.contains(previous.trim_end()) {
        Ok(prompt.replace(previous.trim_end(), seeded.trim_end()))
    } else {
        Ok(format!("{}\n\n{}\n", prompt.trim_end(), seeded.trim_end()))
    }
}
