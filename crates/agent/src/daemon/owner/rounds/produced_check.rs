//! Checks an item's `Produces:` task list at the round's tip before a review is requested.

use agent_core::ids::ItemId;
use agent_core::task_list::{ProducedList, check_like_run};
use agent_runtime::git::Revision;
use agent_runtime::process::error_chain;

use super::PublishError;
use super::checks::{Held, Reviewing};
use super::publish::Site;
use crate::daemon::owner::Owner;

impl Owner {
    /// Checks every `Produces:` task list declared by `reviewing.items` at `reviewing.ready.tip`.
    ///
    /// Returns `Ok(None)` when no item declares `Produces:` (without reading git) or every produced task list exists
    /// at the tip and passes [`check_like_run`]. Returns `Ok(Some(Held::ProducedList { .. }))` on the first send-back
    /// of a tip, or `Ok(Some(Held::Waiting))` if the same tip was already sent back once.
    ///
    /// # Errors
    /// [`PublishError`] when git cannot read the produced file at the round's tip.
    pub(super) async fn check_produced_lists(
        &self,
        site: Site<'_>,
        reviewing: &Reviewing<'_>,
    ) -> Result<Option<Held>, PublishError> {
        let Some(team) = self.parts.state.team(site.team) else {
            return Ok(None);
        };
        let list = team.task_list().list();
        let mut declared: Vec<(ItemId, ProducedList)> = Vec::new();
        let mut problems: Vec<String> = Vec::new();
        for &item_id in reviewing.items {
            match list.produced(item_id) {
                Ok(None) => {}
                Ok(Some(produced)) => declared.push((item_id, produced)),
                Err(error) => problems.push(format!("Item {item_id} has an invalid `Produces:` line:\n{error}")),
            }
        }
        if declared.is_empty() && problems.is_empty() {
            return Ok(None);
        }
        let key = (site.lead.task.clone(), reviewing.ready.tip.clone());
        if self.watch.produced_sent_back.contains(&key) {
            return Ok(Some(Held::Waiting));
        }
        let revision = Revision::Commit(reviewing.ready.tip.clone());
        for (item_id, produced) in declared {
            match reviewing.ready.git.file_at(&revision, produced.path()).await? {
                None => problems.push(format!(
                    "Item {item_id} declares `Produces: task-list {}`, but that file is missing at commit {}.",
                    produced.as_str(),
                    reviewing.ready.tip
                )),
                Some(content) => {
                    if let Err(error) = check_like_run(&content) {
                        problems.push(format!(
                            "Item {item_id} produces `{}`, which `agent run` refuses:\n{}",
                            produced.as_str(),
                            error_chain(&error)
                        ));
                    }
                }
            }
        }
        if problems.is_empty() {
            return Ok(None);
        }
        let text = format!(
            "# Produced task list check failed\n\n{}\n\nFix the produced task list, commit, run `agent gate`, and end with `STATUS: DONE`.",
            problems.join("\n\n")
        );
        Ok(Some(Held::ProducedList {
            tip: reviewing.ready.tip.clone(),
            text,
        }))
    }
}
