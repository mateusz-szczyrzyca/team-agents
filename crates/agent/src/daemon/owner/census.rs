//! Background removed-test comparisons, resumed by the owner loop when their listings finish.

use std::collections::{BTreeMap, BTreeSet};

use agent_core::census::{CensusList, removed_tests};
use agent_core::config::AbsolutePath;
use agent_core::ids::TaskId;
use agent_core::state::CommitId;
use tokio::task::{JoinError, JoinSet};
use tokio_util::sync::CancellationToken;

use super::OwnerError;
use super::rounds::PublishError;
use crate::daemon::gate::CensusQueue;

/// A comparison belongs to one task and the immutable commits being judged.
type Key = (TaskId, CommitId, CommitId);
/// A completed comparison, retaining any listing failure for the publication path.
type Answer = (Key, Result<Vec<String>, PublishError>);

/// Jobs owned and joined by the owner, with successful answers reusable for the same round.
#[derive(Debug, Default)]
pub(super) struct Comparisons {
    /// Jobs still awaiting the gate service.
    jobs: JoinSet<Answer>,
    /// Keys already submitted, so repeated publication ticks do not duplicate jobs.
    pending: BTreeSet<Key>,
    /// Completed answers awaiting or retained after publication's next look.
    ready: BTreeMap<Key, Result<Vec<String>, PublishError>>,
    /// Cancelled when the owner stops even if its inbox, rather than shutdown, closed.
    stopped: CancellationToken,
}

impl Comparisons {
    /// Returns a completed answer, or starts one comparison and leaves publication waiting.
    ///
    /// # Errors
    /// Returns the listing failure retained from the background comparison.
    pub(super) fn get_or_start(
        &mut self,
        queue: CensusQueue,
        source: AbsolutePath,
        key: Key,
        shutdown: &CancellationToken,
    ) -> Result<Option<Vec<String>>, PublishError> {
        if let Some(answer) = self.ready.remove(&key) {
            return match answer {
                Ok(removed) => {
                    self.ready.insert(key, Ok(removed.clone()));
                    Ok(Some(removed))
                }
                Err(error) => Err(error),
            };
        }
        if self.pending.insert(key.clone()) {
            let cancel = shutdown.child_token();
            let stopped = self.stopped.child_token();
            self.jobs.spawn(async move {
                let result = {
                    let comparison = async {
                        let base = list_commit(&queue, &source, &key.1, &cancel).await?;
                        let tip = list_commit(&queue, &source, &key.2, &cancel).await?;
                        Ok(removed_tests(&base, &tip))
                    };
                    tokio::pin!(comparison);
                    tokio::select! {
                        result = &mut comparison => result,
                        () = stopped.cancelled() => {
                            cancel.cancel();
                            comparison.await
                        },
                    }
                };
                (key, result)
            });
        }
        Ok(None)
    }

    /// Waits for the next job without blocking any other owner-loop branch.
    pub(super) async fn next(&mut self) -> Option<Result<Answer, JoinError>> {
        self.jobs.join_next().await
    }

    /// Retains a result and makes its key eligible for consumption or retry after failure.
    ///
    /// # Errors
    /// Returns [`OwnerError::CensusJoin`] if the comparison task panicked.
    pub(super) fn complete(&mut self, answer: Result<Answer, JoinError>) -> Result<(), OwnerError> {
        let (key, result) = answer.map_err(OwnerError::CensusJoin)?;
        self.pending.remove(&key);
        self.ready.insert(key, result);
        Ok(())
    }

    /// Stops and joins comparisons before the owner can release its resources.
    ///
    /// # Errors
    /// Returns [`OwnerError::CensusJoin`] if a comparison task panicked.
    pub(super) async fn stop(&mut self) -> Result<(), OwnerError> {
        self.stopped.cancel();
        while let Some(answer) = self.next().await {
            self.complete(answer)?;
        }
        Ok(())
    }
}

/// Lists one immutable commit, cancelled with the owner's shutdown.
async fn list_commit(
    queue: &CensusQueue,
    source: &AbsolutePath,
    commit: &CommitId,
    cancel: &CancellationToken,
) -> Result<CensusList, PublishError> {
    queue
        .list(source.clone(), commit.clone(), cancel.child_token())
        .await
        .map_err(|source| PublishError::Census {
            commit: commit.clone(),
            source: Box::new(source),
        })
}
