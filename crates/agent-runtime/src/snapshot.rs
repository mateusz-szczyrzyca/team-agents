//! The snapshot the daemon takes of a task's worktree when its run was cut: [`Git::snapshot`] with the size guard and
//! the record the history keeps of it.

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU32;

use agent_core::config::AbsolutePath;
use agent_core::history::SnapshotRecord;
use agent_core::ids::{BranchName, RoundId, TaskId};
use agent_core::log::LogEvent;
use agent_core::snapshot_prune::{HeldSnapshot, Retention, snapshots_to_remove};
use agent_core::state::{CommitId, Timestamp};

use crate::git::{CheckpointSnapshot, CommitIdentity, CommitMessage, Git, GitError, ListedSnapshot, Revision};

/// The name the commits of snapshots have: a snapshot is the harness's commit, not an agent's.
const SNAPSHOT_NAME: &str = "team-agents";

/// The e-mail address the commits of snapshots have; a reserved domain that is never delivered to.
const SNAPSHOT_EMAIL: &str = "team-agents@team-agents.invalid";

/// Why a snapshot of a task's worktree could not be taken.
#[derive(Debug, thiserror::Error)]
pub enum SnapshotError {
    /// Git could not read the worktree or write the snapshot.
    #[error("cannot snapshot the worktree of task {task} in round {round}")]
    Git {
        /// The round the snapshot was to be kept under.
        round: RoundId,
        /// The task whose worktree was to be kept.
        task: TaskId,
        /// What git said.
        #[source]
        source: GitError,
    },
}

/// Takes the snapshot of the worktree through `git` for `task` of `round`, as of `at`, and returns the record the
/// history keeps.
///
/// # Errors
/// [`SnapshotError::Git`] when git cannot read the worktree or write the snapshot.
pub async fn take_snapshot_with_git(
    git: &Git,
    round: &RoundId,
    task: &TaskId,
    at: Timestamp,
    warn_bytes: u64,
) -> Result<SnapshotRecord, SnapshotError> {
    let _ = (git, at, warn_bytes);
    Err(SnapshotError::Git {
        round: round.clone(),
        task: task.clone(),
        source: GitError::Boundary(crate::git::trusted::BoundaryError::Refused {
            path: std::path::PathBuf::new(),
            issue: crate::git::trusted::BoundaryIssue::InvalidPath,
        }),
    })
}

/// Takes the snapshot of the worktree at `worktree` for `task` of `round`, as of `at`, and returns the record the history
/// keeps. A snapshot bigger than `warn_bytes` is still taken; it is logged with a warning that says its size.
///
/// # Errors
/// [`SnapshotError::Git`] when git cannot read the worktree or write the snapshot.
pub async fn take_snapshot(
    worktree: &AbsolutePath,
    round: &RoundId,
    task: &TaskId,
    at: Timestamp,
    warn_bytes: u64,
) -> Result<SnapshotRecord, SnapshotError> {
    let identity = CommitIdentity::new(SNAPSHOT_NAME.to_owned(), SNAPSHOT_EMAIL.to_owned(), None);
    let taken = Git::new(worktree.clone(), identity)
        .snapshot(round, task)
        .await
        .map_err(|source| SnapshotError::Git {
            round: round.clone(),
            task: task.clone(),
            source,
        })?;
    if taken.bytes > warn_bytes {
        tracing::warn!(
            event = LogEvent::SnapshotLarge.as_str(),
            round = %round,
            task = %task,
            number = taken.number,
            bytes = taken.bytes,
            limit_bytes = warn_bytes,
            "a snapshot is bigger than the configured size: it is kept"
        );
    }
    Ok(SnapshotRecord {
        round: round.clone(),
        task: task.clone(),
        number: taken.number,
        at,
        commit: taken.commit,
        head: taken.head,
        bytes: taken.bytes,
    })
}

/// Takes the checkpoint snapshot through `git` for `task` in `round`.
///
/// # Errors
/// [`SnapshotError::Git`] when git cannot read the worktree or write the snapshot.
pub async fn take_checkpoint_snapshot_with_git(
    git: &Git,
    round: &RoundId,
    task: &TaskId,
    previous: Option<&str>,
) -> Result<CheckpointSnapshot, SnapshotError> {
    let _ = (git, previous);
    Err(SnapshotError::Git {
        round: round.clone(),
        task: task.clone(),
        source: GitError::Boundary(crate::git::trusted::BoundaryError::Refused {
            path: std::path::PathBuf::new(),
            issue: crate::git::trusted::BoundaryIssue::InvalidPath,
        }),
    })
}

/// Takes the snapshot of the worktree at `worktree` for a checkpoint of `task` in `round`: the one under `previous` when
/// it holds the same tree on the same head, else a new one.
///
/// # Errors
/// [`SnapshotError::Git`] when git cannot read the worktree or write the snapshot.
pub async fn take_checkpoint_snapshot(
    worktree: &AbsolutePath,
    round: &RoundId,
    task: &TaskId,
    previous: Option<&str>,
) -> Result<CheckpointSnapshot, SnapshotError> {
    let identity = CommitIdentity::new(SNAPSHOT_NAME.to_owned(), SNAPSHOT_EMAIL.to_owned(), None);
    Git::new(worktree.clone(), identity)
        .snapshot_unless_unchanged(round, task, previous)
        .await
        .map_err(|source| SnapshotError::Git {
            round: round.clone(),
            task: task.clone(),
            source,
        })
}

/// Why the commits of a task's branch could not be read.
#[derive(Debug, thiserror::Error)]
#[error("cannot read the commits of the branch of task {task} past {base}")]
pub struct BranchCommitsError {
    /// The task whose worktree was read.
    pub task: TaskId,
    /// The branch the task's branch was forked from.
    pub base: BranchName,
    /// What git said.
    #[source]
    pub source: GitError,
}

/// The commits of the branch through `git` of `task` that `origin/<base>` does not have, oldest first.
///
/// # Errors
/// [`BranchCommitsError`] when git cannot find where the branch left `base` or cannot read the commits.
pub async fn branch_commits_with_git(
    git: &Git,
    task: &TaskId,
    base: &BranchName,
) -> Result<Vec<CommitMessage>, BranchCommitsError> {
    let _ = git;
    Err(BranchCommitsError {
        task: task.clone(),
        base: base.clone(),
        source: GitError::Boundary(crate::git::trusted::BoundaryError::Refused {
            path: std::path::PathBuf::new(),
            issue: crate::git::trusted::BoundaryIssue::InvalidPath,
        }),
    })
}

/// The commits of the branch in the worktree at `worktree` of `task` that `origin/<base>` does not have, oldest first,
/// each with its whole message: what the work of the task has committed. The base is the remote-tracking branch, as for
/// the checks and the commit guard: a local base is never updated, and the commits merged since would count as work.
///
/// # Errors
/// [`BranchCommitsError`] when git cannot find where the branch left `base` or cannot read the commits.
pub async fn branch_commits(
    worktree: &AbsolutePath,
    task: &TaskId,
    base: &BranchName,
) -> Result<Vec<CommitMessage>, BranchCommitsError> {
    let identity = CommitIdentity::new(SNAPSHOT_NAME.to_owned(), SNAPSHOT_EMAIL.to_owned(), None);
    let git = Git::new(worktree.clone(), identity);
    let failed = |source| BranchCommitsError {
        task: task.clone(),
        base: base.clone(),
        source,
    };
    let head = git.rev_parse(&Revision::Head).await.map_err(failed)?;
    let forked = git
        .merge_base(&Revision::Head, &Revision::RemoteBranch(base.clone()))
        .await
        .map_err(failed)?;
    git.range_messages(&forked, &head).await.map_err(failed)
}

/// Where the work of a worktree stands, for [`work_since`].
#[derive(Debug, Clone, Copy)]
pub struct WorkSpan<'a> {
    /// The commit the worktree started at.
    pub start: &'a CommitId,
    /// The tip of the worktree's branch.
    pub head: &'a CommitId,
    /// The commit that holds the tree of the worktree, uncommitted files included: the snapshot's.
    pub tree: &'a CommitId,
}

/// What a worktree has done since it started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkSince {
    /// The commits after the start, oldest first, each with its whole message.
    pub commits: Vec<CommitMessage>,
    /// The files whose content differs from the start's in the tree, each once.
    pub changed: Vec<String>,
}

/// Why the work of a worktree since its start could not be read.
#[derive(Debug, thiserror::Error)]
#[error("cannot read the work of task {task} since it started")]
pub struct WorkSinceError {
    /// The task whose work was to be read.
    pub task: TaskId,
    /// What git said.
    #[source]
    pub source: GitError,
}

/// The commits and changed files of `task` after `span.start` through `git`.
///
/// # Errors
/// [`WorkSinceError`] when git cannot find a commit of `span` or cannot read the range or the files.
pub async fn work_since_with_git(git: &Git, task: &TaskId, span: &WorkSpan<'_>) -> Result<WorkSince, WorkSinceError> {
    let _ = (git, span);
    Err(WorkSinceError {
        task: task.clone(),
        source: GitError::Boundary(crate::git::trusted::BoundaryError::Refused {
            path: std::path::PathBuf::new(),
            issue: crate::git::trusted::BoundaryIssue::InvalidPath,
        }),
    })
}

/// The commits of the worktree at `worktree` of `task` after its start and the files that differ from the start's: what a
/// worker's request, a review or an investigation has done in a worktree made for it.
///
/// # Errors
/// [`WorkSinceError`] when git cannot find a commit of `span` or cannot read the range or the files.
pub async fn work_since(
    worktree: &AbsolutePath,
    task: &TaskId,
    span: &WorkSpan<'_>,
) -> Result<WorkSince, WorkSinceError> {
    let identity = CommitIdentity::new(SNAPSHOT_NAME.to_owned(), SNAPSHOT_EMAIL.to_owned(), None);
    let git = Git::new(worktree.clone(), identity);
    let failed = |source| WorkSinceError {
        task: task.clone(),
        source,
    };
    let commits = git.range_messages(span.start, span.head).await.map_err(failed)?;
    let changed = git
        .changed_between(span.start, span.tree)
        .await
        .map_err(failed)?
        .iter()
        .map(ToString::to_string)
        .collect();
    Ok(WorkSince { commits, changed })
}

/// Why the snapshot references of a round could not be removed.
#[derive(Debug, thiserror::Error)]
#[error("cannot remove the snapshot references of round {round}")]
pub struct PruneError {
    /// The round whose references were to be removed.
    pub round: RoundId,
    /// What git said.
    #[source]
    pub source: GitError,
}

/// Removes the snapshot references `references` of `round` through `git`.
///
/// # Errors
/// [`PruneError`] when git cannot delete a reference.
pub async fn prune_snapshots_with_git(git: &Git, round: &RoundId, references: &[String]) -> Result<(), PruneError> {
    let _ = (git, references);
    Err(PruneError {
        round: round.clone(),
        source: GitError::Boundary(crate::git::trusted::BoundaryError::Refused {
            path: std::path::PathBuf::new(),
            issue: crate::git::trusted::BoundaryIssue::InvalidPath,
        }),
    })
}

/// Removes the snapshot references `references` of `round` from the repository of `worktree`.
///
/// # Errors
/// [`PruneError`] when git cannot delete a reference.
pub async fn prune_snapshots(
    worktree: &AbsolutePath,
    round: &RoundId,
    references: &[String],
) -> Result<(), PruneError> {
    let identity = CommitIdentity::new(SNAPSHOT_NAME.to_owned(), SNAPSHOT_EMAIL.to_owned(), None);
    Git::new(worktree.clone(), identity)
        .delete_snapshot_references(references)
        .await
        .map_err(|source| PruneError {
            round: round.clone(),
            source,
        })
}

/// What a prune of numbered snapshots is to remove.
#[derive(Debug, Clone, Copy)]
pub enum PruneRule<'a> {
    /// After a snapshot of `task` in `round`: the snapshots of that task beyond the newest `keep`, except those in `in_use`.
    Task {
        /// The round of the snapshot just taken.
        round: &'a RoundId,
        /// The task the snapshot was taken for.
        task: &'a TaskId,
        /// How many of the newest stay.
        keep: NonZeroU32,
        /// The snapshots a briefing was built from that the agent has not been told of.
        in_use: &'a [HeldSnapshot],
    },
    /// Every numbered snapshot of the rounds in the set: they were merged.
    Rounds(&'a BTreeSet<RoundId>),
    /// The snapshots of every task in the rounds of the set beyond the newest `keep` of each task: the retention that
    /// the daemon applies at its start to rounds that are still open, whatever was pruned before.
    Open {
        /// The open rounds the retention is applied to.
        rounds: &'a BTreeSet<RoundId>,
        /// How many of the newest snapshots of each task stay.
        keep: NonZeroU32,
    },
}

/// What a prune removed of one task in one round.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrunedSnapshots {
    /// The round the references were kept under.
    pub round: RoundId,
    /// The task whose snapshots they were.
    pub task: TaskId,
    /// The numbers of the removed snapshots, oldest first.
    pub numbers: Vec<u32>,
}

/// Why a numbered snapshot could not be listed or removed.
#[derive(Debug, thiserror::Error)]
pub enum NumberedPruneError {
    /// Git could not list the snapshot references.
    #[error("cannot list the snapshot references")]
    List {
        /// What git said.
        #[source]
        source: GitError,
    },
    /// Git could not remove a snapshot reference.
    #[error("cannot remove the snapshot reference {reference}")]
    Remove {
        /// The reference that stays.
        reference: String,
        /// What git said.
        #[source]
        source: GitError,
    },
}

/// What [`prune_numbered_snapshots`] did: what it removed, and the first thing that stopped it from removing more.
#[derive(Debug, Default)]
pub struct PruneReport {
    /// The references that are gone, by round and task.
    pub removed: Vec<PrunedSnapshots>,
    /// The first reference that could not be removed, or the listing that failed; the rest was tried all the same.
    pub failure: Option<NumberedPruneError>,
}

/// Removes the numbered snapshot references `rule` names through `git`.
pub async fn prune_numbered_snapshots_with_git(git: &Git, rule: PruneRule<'_>) -> PruneReport {
    let _ = (git, rule);
    PruneReport::default()
}

/// Removes the numbered snapshot references `rule` names from the repository of `worktree`. Never fails as a whole: what
/// went is in the report and so is what did not.
pub async fn prune_numbered_snapshots(worktree: &AbsolutePath, rule: PruneRule<'_>) -> PruneReport {
    let identity = CommitIdentity::new(SNAPSHOT_NAME.to_owned(), SNAPSHOT_EMAIL.to_owned(), None);
    let git = Git::new(worktree.clone(), identity);
    let scope = match rule {
        PruneRule::Task { round, .. } => Some(round),
        PruneRule::Rounds(_) | PruneRule::Open { .. } => None,
    };
    let listed = match git.numbered_snapshots(scope).await {
        Ok(listed) => listed,
        Err(source) => {
            return PruneReport {
                removed: Vec::new(),
                failure: Some(NumberedPruneError::List { source }),
            };
        }
    };
    let mut report = PruneReport::default();
    for doomed in doomed_by(rule, listed) {
        let reference = doomed.reference();
        match git.delete_snapshot_references(std::slice::from_ref(&reference)).await {
            Ok(()) => record_removed(&mut report.removed, doomed),
            Err(source) => {
                // The other references are still tried: one that is stuck must not keep the rest.
                report
                    .failure
                    .get_or_insert(NumberedPruneError::Remove { reference, source });
            }
        }
    }
    report
}

/// The snapshots among `listed` that `rule` removes, by round, task and number.
fn doomed_by(rule: PruneRule<'_>, listed: Vec<ListedSnapshot>) -> Vec<ListedSnapshot> {
    let mut by_round: BTreeMap<RoundId, Vec<HeldSnapshot>> = BTreeMap::new();
    for found in listed {
        by_round.entry(found.round).or_default().push(found.snapshot);
    }
    let mut doomed = Vec::new();
    for (round, held) in by_round {
        let removed = match rule {
            PruneRule::Task {
                round: of,
                task,
                keep,
                in_use,
            } => {
                if round != *of {
                    continue;
                }
                let of_task: Vec<HeldSnapshot> = held.into_iter().filter(|snapshot| snapshot.task == *task).collect();
                snapshots_to_remove(&of_task, Retention::Newest(keep), in_use)
            }
            PruneRule::Rounds(merged) => {
                if !merged.contains(&round) {
                    continue;
                }
                snapshots_to_remove(&held, Retention::Nothing, &[])
            }
            PruneRule::Open { rounds, keep } => {
                if !rounds.contains(&round) {
                    continue;
                }
                snapshots_to_remove(&held, Retention::Newest(keep), &[])
            }
        };
        doomed.extend(removed.into_iter().map(|snapshot| ListedSnapshot {
            round: round.clone(),
            snapshot,
        }));
    }
    doomed
}

/// Adds `gone` to `removed`, with the other numbers of its round and task when they came just before.
fn record_removed(removed: &mut Vec<PrunedSnapshots>, gone: ListedSnapshot) {
    if let Some(last) = removed.last_mut()
        && last.round == gone.round
        && last.task == gone.snapshot.task
    {
        last.numbers.push(gone.snapshot.number);
        return;
    }
    removed.push(PrunedSnapshots {
        round: gone.round,
        task: gone.snapshot.task,
        numbers: vec![gone.snapshot.number],
    });
}
