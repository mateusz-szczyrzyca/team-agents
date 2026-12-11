//! The census listings of commits, served by the gate service between its gates.
//!
//! The precheck of a round needs the tests a commit lists: the merge base's and the tip's. A listing runs
//! `cargo nextest list` in a verification checkout of that commit, through the same one-slot supervisor as a gate, so the
//! machine still runs one command of this service at a time. The listing of a commit is cached in
//! `AGENTS_HOME/verify/census/<commit>.json` and read back by every later request for it: a base commit is listed once.

use std::path::PathBuf;
use std::time::Duration;

use agent_core::census::CensusList;
use agent_core::config::AbsolutePath;
use agent_core::state::CommitId;
use agent_runtime::text_file::{read_text_file, replace_text_file};
use agent_runtime::verification::{VerificationCheckout, VerificationRequest};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use super::{GateError, RunControl, Service, absolute};

/// How long one listing may run before it is stopped and the request fails.
const CENSUS_TIMEOUT: Duration = Duration::from_secs(3600);

/// The largest cached listing read back: a listing of a large workspace is a few megabytes of JSON.
const CENSUS_CACHE_BYTES: usize = 64 * 1024 * 1024;

/// A request for the listing of one commit, answered by the gate service.
pub(in crate::daemon) struct CensusJob {
    /// The repository whose objects hold the commit: the listing checks the commit out from it.
    pub(super) source: AbsolutePath,
    /// The commit to list.
    pub(super) head: CommitId,
    /// Cancelled when the requester gives up: a listing that runs is stopped.
    pub(super) cancel: CancellationToken,
    /// Where the answer goes: the requester waits for it.
    pub(super) reply: oneshot::Sender<Result<CensusList, GateError>>,
}

/// The way to the census requests of the gate service.
#[derive(Debug, Clone)]
pub(in crate::daemon) struct CensusQueue {
    /// The requests waiting, oldest first.
    jobs: mpsc::Sender<CensusJob>,
}

impl CensusQueue {
    /// A queue and the end the service takes requests from.
    pub(in crate::daemon) fn new() -> (Self, mpsc::Receiver<CensusJob>) {
        let (jobs, waiting) = mpsc::channel(super::QUEUE);
        (Self { jobs }, waiting)
    }

    /// Asks the service for the listing of `head` in `source` and waits for it.
    ///
    /// # Errors
    /// [`GateError::CensusQueueFull`] or [`GateError::CensusStopped`] when the request is not queued or not answered, and
    /// the listing's own error otherwise.
    pub(in crate::daemon) async fn list(
        &self,
        source: AbsolutePath,
        head: CommitId,
        cancel: CancellationToken,
    ) -> Result<CensusList, GateError> {
        let (reply, answer) = oneshot::channel();
        self.jobs
            .try_send(CensusJob {
                source,
                head,
                cancel,
                reply,
            })
            .map_err(|refused| match refused {
                mpsc::error::TrySendError::Full(_) => GateError::CensusQueueFull,
                mpsc::error::TrySendError::Closed(_) => GateError::CensusStopped,
            })?;
        answer
            .await
            .map_err(|_stopped: oneshot::error::RecvError| GateError::CensusStopped)?
    }
}

impl Service {
    /// Answers `job` with the listing of its commit; a requester that has gone away is only logged.
    pub(super) async fn serve_census(&mut self, job: CensusJob) {
        let CensusJob {
            source,
            head,
            cancel,
            reply,
        } = job;
        let answer = self.census_listing(&source, &head, &cancel).await;
        if reply.send(answer).is_err() {
            tracing::warn!(head = %head, "the census requester went away before the listing was answered");
        }
    }

    /// The listing of `head`: the cached one, or a new one from a verification checkout, which is then cached.
    async fn census_listing(
        &self,
        source: &AbsolutePath,
        head: &CommitId,
        cancel: &CancellationToken,
    ) -> Result<CensusList, GateError> {
        let path = self.census_path(head)?;
        if let Some(cached) =
            read_text_file(&path, CENSUS_CACHE_BYTES)
                .await
                .map_err(|source| GateError::CensusCache {
                    path: path.clone(),
                    source,
                })?
        {
            return serde_json::from_str(&cached.text).map_err(|source| GateError::CensusCacheParse {
                path: path.clone(),
                source,
            });
        }
        let log = path.with_extension("list.log");
        let directory = path.with_extension("work");
        let checkout = VerificationCheckout::prepare(VerificationRequest {
            directory: absolute(&directory)?,
            source: source.clone(),
            head: head.clone(),
            policy: self.verify,
            test_lock: absolute(&self.test_lock)?,
            temporary_root: absolute(&std::env::temp_dir())?,
            support: self.support,
        })
        .await
        .map_err(|source| GateError::Verification { source })?;
        let listed = self
            .list_checkout(
                RunControl {
                    timeout: CENSUS_TIMEOUT,
                    cancel,
                },
                &checkout,
                &log,
            )
            .await;
        let cleanup = checkout.close().await;
        let listed = listed?;
        cleanup?;
        let text = serde_json::to_string(&listed).map_err(|source| GateError::CensusCacheParse {
            path: path.clone(),
            source,
        })?;
        replace_text_file(&path, &text, 0o600)
            .await
            .map_err(|source| GateError::CensusCacheWrite {
                path: path.clone(),
                source,
            })?;
        Ok(listed)
    }

    /// Where the listing of `head` is cached: one file per commit under the daemon's home.
    fn census_path(&self, head: &CommitId) -> Result<PathBuf, GateError> {
        let directory = self.parts.store.home().root().join("verify").join("census");
        std::fs::create_dir_all(&directory).map_err(|source| GateError::CensusDirectory {
            path: directory.clone(),
            source,
        })?;
        Ok(directory.join(format!("{}.json", head.as_str())))
    }
}
