//! Checks an item's `Produces:` task list at the round's tip before a review is requested.

use std::collections::BTreeSet;
use std::io::Write;
use std::path::{Path, PathBuf};

use agent_core::ids::{ItemId, TaskId};
use agent_core::log::LogEvent;
use agent_core::prompt::Variables;
use agent_core::state::{CommitId, Timestamp};
use agent_core::task_list::{ProducedList, check_like_run};
use agent_runtime::git::Revision;
use agent_runtime::process::error_chain;

use super::checks::{Held, Reviewing};
use super::publish::{Site, items_of};
use super::{Announcement, AutopilotNotice, PublishError};
use crate::daemon::owner::teams::Look;
use crate::daemon::owner::{Owner, OwnerError, Why};
use crate::daemon::pr::Publication;

/// Protected per-task sidecar file recording tips already sent back for a failed produced-list check.
const PRODUCED_SENT_BACK_FILE: &str = "produced-sent-back.json";

/// Why the durable produced-list send-back record could not be read or written.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ProducedSentBackError {
    /// Reading the sidecar file failed.
    #[error("cannot read produced send-back record {path:?}")]
    Read {
        /// Sidecar file path.
        path: PathBuf,
        /// Underlying OS error.
        source: std::io::Error,
    },
    /// Parsing the sidecar file JSON failed.
    #[error("invalid produced send-back record {path:?}")]
    Parse {
        /// Sidecar file path.
        path: PathBuf,
        /// JSON parser error.
        source: serde_json::Error,
    },
    /// Serializing the sidecar file JSON failed.
    #[error("cannot serialize produced send-back record {path:?}")]
    Serialize {
        /// Sidecar file path.
        path: PathBuf,
        /// JSON serializer error.
        source: serde_json::Error,
    },
    /// Creating, syncing, or persisting the sidecar file failed.
    #[error("cannot write produced send-back record {path:?}")]
    Write {
        /// Sidecar file path.
        path: PathBuf,
        /// Underlying OS error.
        source: std::io::Error,
    },
    /// The blocking I/O task panicked or was cancelled.
    #[error("cannot finish produced send-back record write {path:?}")]
    Join {
        /// Sidecar file path.
        path: PathBuf,
        /// Blocking task join error.
        source: tokio::task::JoinError,
    },
}

/// Loads the set of commit tips already sent back for a produced-list failure from `path`.
async fn load_produced_sent_back(path: PathBuf) -> Result<BTreeSet<CommitId>, ProducedSentBackError> {
    match tokio::fs::read_to_string(&path).await {
        Ok(text) => serde_json::from_str(&text).map_err(|source| ProducedSentBackError::Parse { path, source }),
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => Ok(BTreeSet::new()),
        Err(source) => Err(ProducedSentBackError::Read { path, source }),
    }
}

/// Atomically adds `tip` to the produced-list send-back record at `path`.
fn persist_produced_sent_back(path: &Path, tip: &CommitId) -> Result<(), ProducedSentBackError> {
    let mut tips: BTreeSet<CommitId> = match std::fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text).map_err(|source| ProducedSentBackError::Parse {
            path: path.to_path_buf(),
            source,
        })?,
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => BTreeSet::new(),
        Err(source) => {
            return Err(ProducedSentBackError::Read {
                path: path.to_path_buf(),
                source,
            });
        }
    };
    if !tips.insert(tip.clone()) {
        return Ok(());
    }
    let bytes = serde_json::to_vec(&tips).map_err(|source| ProducedSentBackError::Serialize {
        path: path.to_path_buf(),
        source,
    })?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|source| ProducedSentBackError::Write {
            path: path.to_path_buf(),
            source,
        })?;
        let mut temp = tempfile::NamedTempFile::new_in(parent).map_err(|source| ProducedSentBackError::Write {
            path: path.to_path_buf(),
            source,
        })?;
        temp.write_all(&bytes).map_err(|source| ProducedSentBackError::Write {
            path: path.to_path_buf(),
            source,
        })?;
        temp.as_file()
            .sync_all()
            .map_err(|source| ProducedSentBackError::Write {
                path: path.to_path_buf(),
                source,
            })?;
        temp.persist(path).map_err(|error| ProducedSentBackError::Write {
            path: path.to_path_buf(),
            source: error.error,
        })?;
    }
    Ok(())
}

impl Owner {
    /// Protected sidecar path storing commit tips already sent back for a failed produced-list check of `task`.
    fn produced_sent_back_file(&self, task: &TaskId) -> PathBuf {
        self.parts.store.home().records_dir(task).join(PRODUCED_SENT_BACK_FILE)
    }

    /// Checks every `Produces:` task list declared by `reviewing.items` at `reviewing.ready.tip`.
    ///
    /// Returns `Ok(None)` when no item declares `Produces:` (without reading git or disk) or every produced task list
    /// exists at the tip and passes [`check_like_run`]. Returns `Ok(Some(Held::ProducedList { .. }))` on the first
    /// send-back of a tip, or `Ok(Some(Held::ProducedListRepeat { .. }))` if the same tip was already sent back once
    /// (including across daemon restarts).
    ///
    /// # Errors
    /// [`PublishError`] when git cannot read the produced file at the round's tip or the durable send-back record
    /// cannot be read.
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
        let sent_back = load_produced_sent_back(self.produced_sent_back_file(&site.lead.task)).await?;
        if sent_back.contains(&reviewing.ready.tip) {
            let reason = format!(
                "The produced task list check failed at commit {}, and the lead was already sent back once for this tip without fixing it:\n{}",
                reviewing.ready.tip,
                problems.join("\n")
            );
            return Ok(Some(Held::ProducedListRepeat {
                tip: reviewing.ready.tip.clone(),
                reason,
            }));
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

    /// Sends the round's lead back with the produced-list failure text, persists the tip marker durably, and logs
    /// `checks_decided` (`sent_back`, `produced_list`).
    ///
    /// # Errors
    /// [`OwnerError`] when waking the lead or persisting the send-back record fails.
    pub(super) async fn send_back_produced_list(
        &mut self,
        site: Site<'_>,
        tip: CommitId,
        text: String,
        look: &mut Look,
    ) -> Result<(), OwnerError> {
        self.release(&site.lead.task, Why::Gate(text.clone()), look)?;
        if matches!(self.reasons.get(&site.lead.task), Some(Why::Gate(queued)) if *queued == text) {
            let path = self.produced_sent_back_file(&site.lead.task);
            let record_path = path.clone();
            let record_tip = tip.clone();
            tokio::task::spawn_blocking(move || persist_produced_sent_back(&record_path, &record_tip))
                .await
                .map_err(|source| ProducedSentBackError::Join { path, source })??;
            tracing::info!(
                event = LogEvent::ChecksDecided.as_str(),
                outcome = "sent_back",
                reason = "produced_list",
                team = %site.team,
                task = %site.lead.task,
                tip = %tip,
                "a produced task list is missing or invalid: the round is sent back to its lead"
            );
        }
        Ok(())
    }

    /// Notifies the human directly (once per `(team, task, tip)` per daemon lifetime) when a lead finishes again on a
    /// tip whose produced task list already failed once.
    pub(super) fn notify_produced_list_held(
        &mut self,
        site: Site<'_>,
        publication: &Publication,
        tip: &CommitId,
        reason: &str,
        now: Timestamp,
    ) {
        let announcement = Announcement::ProducedListHeld {
            team: site.team.clone(),
            task: site.lead.task.clone(),
            tip: tip.clone(),
        };
        if !self.watch.announced.insert(announcement) {
            return;
        }
        let items = items_of(publication);
        let round_ids = self.open_publication_rounds(site.team, &items);
        let rounds = round_ids.iter().map(ToString::to_string).collect::<Vec<_>>().join(", ");
        let values = Variables::new()
            .with("team", site.team.as_str())
            .and_then(|values| values.with("items", items.join(", ")))
            .and_then(|values| values.with("reason", reason))
            .and_then(|values| values.with("rounds", rounds))
            .and_then(|values| values.with("task", site.lead.task.as_str()));
        self.tell_human(site.pulls, AutopilotNotice::HandoverHeld, values, site.lead, now);
    }

    /// Removes the durable produced-list send-back record of `task` once its round publishes.
    pub(super) async fn clear_produced_sent_back(&self, task: &TaskId) {
        let path = self.produced_sent_back_file(task);
        if let Err(error) = tokio::fs::remove_file(&path).await
            && error.kind() != std::io::ErrorKind::NotFound
        {
            // Cleanup after a successful publish: log and continue so publication is not aborted.
            tracing::warn!(
                task = %task,
                path = %path.display(),
                %error,
                "cannot remove produced send-back record after publication"
            );
        }
    }
}
