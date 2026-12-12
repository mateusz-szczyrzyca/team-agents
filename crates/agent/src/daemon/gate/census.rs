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
use agent_runtime::verification::{VerificationCheckout, VerificationError, VerificationRequest};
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
                cancel: cancel.clone(),
                reply,
            })
            .map_err(|refused| match refused {
                mpsc::error::TrySendError::Full(_) => GateError::CensusQueueFull,
                mpsc::error::TrySendError::Closed(_) => GateError::CensusStopped,
            })?;
        tokio::select! {
            result = answer => result.map_err(|_stopped: oneshot::error::RecvError| GateError::CensusStopped)?,
            () = cancel.cancelled() => Err(GateError::Cancelled),
        }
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
        let path = self.census_path(head).await?;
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
        let attempt = Self::census_attempt(&path).await?;
        let listed = self.list_census_attempt(source, head, cancel, &attempt).await;
        let cleanup = tokio::fs::remove_dir_all(&attempt)
            .await
            .map_err(|source| GateError::Verification {
                source: VerificationError::Io {
                    operation: "remove census attempt",
                    path: attempt,
                    source,
                },
            });
        let listed = match listed {
            Ok(listed) => {
                cleanup?;
                listed
            }
            Err(error) => {
                if let Err(cleanup) = cleanup {
                    // Preserve the listing failure and report a second failure during teardown.
                    tracing::warn!(head = %head, error = %cleanup, "cannot remove failed census attempt");
                }
                return Err(error);
            }
        };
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

    /// Allocates a directory owned by this attempt, without reusing leftovers from a crashed daemon.
    async fn census_attempt(cache: &std::path::Path) -> Result<PathBuf, GateError> {
        let mut number = 0_u64;
        loop {
            let directory = cache.with_extension(format!("attempt-{number}"));
            match tokio::fs::create_dir(&directory).await {
                Ok(()) => return Ok(directory),
                Err(source) => {
                    if source.kind() == std::io::ErrorKind::AlreadyExists
                        && let Some(next) = number.checked_add(1)
                    {
                        number = next;
                        continue;
                    }
                    return Err(GateError::CensusDirectory {
                        path: directory,
                        source,
                    });
                }
            }
        }
    }

    /// Runs one isolated attempt and removes its verification checkout before returning.
    async fn list_census_attempt(
        &self,
        source: &AbsolutePath,
        head: &CommitId,
        cancel: &CancellationToken,
        attempt: &std::path::Path,
    ) -> Result<CensusList, GateError> {
        let log = attempt.join("list.log");
        let directory = attempt.join("work");
        let source_git = match self.parts.store.home().worktree_of(source.as_path()) {
            Some((_repo, task)) => self.task_git.git(&task, source, super::lookup_identity()),
            None => agent_runtime::git::Git::new(source.clone(), super::lookup_identity()),
        };
        let checkout = VerificationCheckout::prepare_with_git(
            VerificationRequest {
                directory: absolute(&directory)?,
                source: source.clone(),
                head: head.clone(),
                policy: self.verify.fresh_target(),
                test_lock: absolute(&self.test_lock)?,
                temporary_root: absolute(&std::env::temp_dir())?,
                support: self.support,
            },
            source_git,
            self.parts.store.home(),
        )
        .await
        .map_err(|source| GateError::Verification { source })?;
        let listed = self
            .list_checkout(
                RunControl {
                    timeout: CENSUS_TIMEOUT,
                    cancel,
                    task: None,
                    lock_mark: None,
                },
                &checkout,
                &log,
            )
            .await;
        let cleanup = checkout.close().await;
        match listed {
            Ok(listed) => {
                cleanup?;
                Ok(listed)
            }
            Err(error) => {
                if let Err(cleanup) = cleanup {
                    // Preserve the listing failure while reporting a second failure during teardown.
                    tracing::warn!(head = %head, error = %cleanup, "cannot remove census verification checkout");
                }
                Err(error)
            }
        }
    }

    /// Where the listing of `head` is cached: one file per commit under the daemon's home.
    async fn census_path(&self, head: &CommitId) -> Result<PathBuf, GateError> {
        let directory = self.parts.store.home().root().join("verify").join("census");
        tokio::fs::create_dir_all(&directory)
            .await
            .map_err(|source| GateError::CensusDirectory {
                path: directory.clone(),
                source,
            })?;
        Ok(directory.join(format!("{}.json", head.as_str())))
    }
}
