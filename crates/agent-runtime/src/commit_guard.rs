//! The check of a commit about to be made, over real git: the rule of
//! [`agent_core::decide::commit_guard`] asked in a hook of `git commit`, while the commit is only staged.
//!
//! This reads and decides and writes nothing: no ref, no index, no file of the checkout. A commit that is already made —
//! on the remote or not — is never touched; where one slipped through, the checks before the review find it.

pub mod hooks;
pub mod text;

use agent_core::config::{Checks, PublicationMode};
use agent_core::decide::commit_guard::{PendingCommit, Verdict, frozen_tests, judge_commit};
use agent_core::ids::BranchName;
use agent_core::repo_path::RepoPath;
use agent_core::state::CommitId;

use crate::git::{Git, GitError, Revision, StagedAgainst};

/// The exit status of `agent guard-commit` that refuses a commit, and that the hook stops on: every other status of the
/// program (it cannot start, it cannot write, it was usage) lets the commit through.
pub const COMMIT_REFUSED_STATUS: u8 = 86;

/// Whether the commit about to be made is a new one or replaces the last one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommitKind {
    /// A commit on top of `HEAD`: what it changes is the index against `HEAD`.
    New,
    /// `git commit --amend`: the commit replaces `HEAD`, so what it changes is the index against the parent of `HEAD`.
    Amend,
}

/// A step of the check that git can fail.
#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::Display)]
pub enum GuardStep {
    /// Telling where the checkout keeps the files of an operation in progress.
    #[strum(serialize = "looking for an operation in progress")]
    Operation,
    /// Reading what `HEAD` is, and its parent.
    #[strum(serialize = "reading HEAD")]
    Head,
    /// Finding where the branch left its base.
    #[strum(serialize = "finding the merge base with the base branch")]
    MergeBase,
    /// Reading the commits of the round.
    #[strum(serialize = "reading the commits of the round")]
    Commits,
    /// Reading what the index changes.
    #[strum(serialize = "reading the staged changes")]
    Staged,
    /// Checking whether a commit the merge in progress brings in belongs to the base branch.
    #[strum(serialize = "checking whether the merge brings in a commit of the base")]
    Ancestor,
}

/// Why a commit cannot be judged.
#[derive(Debug, thiserror::Error)]
pub enum GuardError {
    /// Git failed in a step.
    #[error("git failed while {step}")]
    Git {
        /// What was being done.
        step: GuardStep,
        /// What git said.
        source: GitError,
    },
    /// A file that tells an operation is in progress cannot be looked at.
    #[error("cannot look for {path:?}")]
    Look {
        /// The file.
        path: std::path::PathBuf,
        /// What the operating system said.
        source: std::io::Error,
    },
    /// The file that names the commits of a merge in progress cannot be read.
    #[error("cannot read the commits of the merge in progress at {path:?}")]
    MergeCommits {
        /// The file (`MERGE_HEAD`).
        path: std::path::PathBuf,
        /// What the operating system said.
        source: std::io::Error,
    },
    /// The file that names the commits of a merge in progress holds a line that is no commit ID.
    #[error("the merge in progress names {value:?}, which is no commit ID")]
    MergeCommitValue {
        /// What the file says instead of a commit ID, cut to a line.
        value: String,
        /// Why the text is not a commit ID.
        source: agent_core::state::InvalidCommitId,
    },
}

/// What is under way in the checkout when a commit is made, if it is not a commit the agent writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operation {
    /// A merge: its commit holds what the other side brings.
    Merge,
    /// A cherry-pick.
    CherryPick,
    /// A revert.
    Revert,
    /// A rebase: its commits are the ones it replays.
    Rebase,
}

/// What the check says about a commit about to be made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Judged {
    /// The rule was asked.
    Verdict(Verdict),
    /// The commit is made by an operation that replays or joins other commits: it is not judged here.
    NotAuthored(Operation),
    /// The commit is the merge of a team that publishes every item from its own branch, and the merge brings in a
    /// commit that is no part of `origin/<base>` as last fetched: another item's work.
    ForeignMerge {
        /// The commit the merge in progress brings in that is no part of `origin/<base>`.
        merged: CommitId,
    },
}

/// The file git keeps the commits of a merge in progress in: one per line.
const MERGE_HEAD_FILE: &str = "MERGE_HEAD";

/// The files whose presence in the git directory says which [`Operation`] is under way, in the order they are looked for.
const OPERATION_FILES: [(&str, Operation); 5] = [
    (MERGE_HEAD_FILE, Operation::Merge),
    ("CHERRY_PICK_HEAD", Operation::CherryPick),
    ("REVERT_HEAD", Operation::Revert),
    ("rebase-merge", Operation::Rebase),
    ("rebase-apply", Operation::Rebase),
];

/// The operation under way in the checkout of `git`, if one is.
///
/// # Errors
/// [`GuardError::Git`] when git cannot say where the files of an operation are; [`GuardError::Look`].
pub async fn operation_in_progress(git: &Git) -> Result<Option<Operation>, GuardError> {
    for (name, operation) in OPERATION_FILES {
        let path = git.git_path(name).await.map_err(|source| GuardError::Git {
            step: GuardStep::Operation,
            source,
        })?;
        match tokio::fs::try_exists(&path).await {
            Ok(true) => return Ok(Some(operation)),
            Ok(false) => {}
            Err(source) => return Err(GuardError::Look { path, source }),
        }
    }
    Ok(None)
}

/// `step` as the way to turn the failure of a git call into a [`GuardError`].
fn at(step: GuardStep) -> impl Fn(GitError) -> GuardError {
    move |source| GuardError::Git { step, source }
}

/// The first commit the merge in progress brings in that is no part of `base` as last fetched, or nothing when every
/// commit it brings in is part of it. Each line of [`MERGE_HEAD_FILE`] is such a commit, and merging it brings exactly
/// that commit into the branch: a commit of another item's work, which a team that publishes every item from its own
/// branch must not merge. Nothing is fetched and nothing is changed.
///
/// # Errors
/// [`GuardError::Git`] when git cannot look for the file or cannot say whether a commit is part of the base;
/// [`GuardError::MergeCommits`] when the file cannot be read; [`GuardError::MergeCommitValue`] when a line is no
/// commit ID.
async fn foreign_merged(git: &Git, base: &BranchName) -> Result<Option<CommitId>, GuardError> {
    let path = git.git_path(MERGE_HEAD_FILE).await.map_err(at(GuardStep::Operation))?;
    let commits = tokio::fs::read_to_string(&path)
        .await
        .map_err(|source| GuardError::MergeCommits { path, source })?;
    for line in commits.lines().map(str::trim).filter(|line| !line.is_empty()) {
        let merged = line
            .parse::<CommitId>()
            .map_err(|source| GuardError::MergeCommitValue {
                value: line.to_owned(),
                source,
            })?;
        let in_base = git
            .is_ancestor(&Revision::Commit(merged.clone()), &Revision::RemoteBranch(base.clone()))
            .await
            .map_err(at(GuardStep::Ancestor))?;
        if !in_base {
            return Ok(Some(merged));
        }
    }
    Ok(None)
}

/// The commit that a merge in progress in the checkout of `git` brings in and that is no part of `origin/<base>` as
/// last fetched, for the `publication` of a team that publishes every item from its own branch; nothing for any other
/// team, and when no merge is in progress. It needs none of the test files of a repository's checks, so a repository
/// without them has its merges judged too.
///
/// # Errors
/// [`GuardError::Git`] for a step git fails; [`GuardError::Look`]; [`GuardError::MergeCommits`];
/// [`GuardError::MergeCommitValue`].
pub async fn foreign_merge(
    git: &Git,
    base: &BranchName,
    publication: PublicationMode,
) -> Result<Option<CommitId>, GuardError> {
    match publication {
        PublicationMode::Integration => Ok(None),
        PublicationMode::PerItem => match operation_in_progress(git).await? {
            Some(Operation::Merge) => foreign_merged(git, base).await,
            Some(Operation::CherryPick | Operation::Revert | Operation::Rebase) | None => Ok(None),
        },
    }
}

/// Whether the commit with `subject` that is about to be made in the checkout of `git` may be made, for the branch that
/// started at the base branch `base`, under the test files of `rules`.
///
/// The base is the remote-tracking branch as it was last fetched: nothing is fetched here. A merge is judged only for
/// the `publication` of a team that publishes every item from its own branch: every commit it brings in has then to be
/// a commit of `origin/<base>` — [`Judged::ForeignMerge`] says which one of them is not. Every other run's merge keeps
/// the judging it has today: it is not judged.
///
/// # Errors
/// [`GuardError::Git`] for a step git fails; [`GuardError::Look`]; [`GuardError::MergeCommits`];
/// [`GuardError::MergeCommitValue`].
pub async fn judge_staged(
    git: &Git,
    rules: &Checks,
    base: &BranchName,
    subject: &str,
    kind: CommitKind,
    publication: PublicationMode,
) -> Result<Judged, GuardError> {
    if let Some(operation) = operation_in_progress(git).await? {
        if operation == Operation::Merge
            && publication == PublicationMode::PerItem
            && let Some(merged) = foreign_merged(git, base).await?
        {
            return Ok(Judged::ForeignMerge { merged });
        }
        return Ok(Judged::NotAuthored(operation));
    }
    let head = git.rev_parse(&Revision::Head).await.map_err(at(GuardStep::Head))?;
    // The commit that is made sits on `parent`: `HEAD`, or for an amend what `HEAD` sat on.
    let parent = match kind {
        CommitKind::New => Some(head),
        CommitKind::Amend => git
            .resolve_commit(&format!("{head}^"))
            .await
            .map_err(at(GuardStep::Head))?,
    };
    let (commits, against) = match parent {
        Some(parent) => {
            let merge_base = git
                .merge_base(&Revision::RemoteBranch(base.clone()), &Revision::Commit(parent.clone()))
                .await
                .map_err(at(GuardStep::MergeBase))?;
            let commits = git
                .range_commits(&merge_base, &parent)
                .await
                .map_err(at(GuardStep::Commits))?;
            (commits, StagedAgainst::Commit(parent))
        }
        // An amended commit with no parent is the first of its history: nothing came before it to freeze a test.
        None => (Vec::new(), StagedAgainst::EmptyTree),
    };
    let files = git.staged_changes(&against).await.map_err(at(GuardStep::Staged))?;
    let frozen = frozen_tests(rules, &commits);
    Ok(Judged::Verdict(judge_commit(
        rules,
        &frozen,
        &PendingCommit { subject, files: &files },
    )))
}

/// A commit of a run that the guard would have refused, as [`judge_run`] finds it afterwards.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bypassed {
    /// The commit.
    pub commit: CommitId,
    /// The files that made the guard refuse it: the frozen tests it edited, or the other files of a `TEST-FIX:` commit.
    pub paths: Vec<RepoPath>,
}

/// The commits after `from` up to `to` that the guard would refuse, in order: the second look at a run, whatever way its
/// commits were made (`--no-verify`, `-c core.hooksPath=`, a cleaned environment).
///
/// A merge commit is not judged. Every other commit is judged by [`judge_commit`] against the tests that the `RED:`
/// commits behind it froze, from the merge base with `origin/<base>` as last fetched. Nothing is changed.
///
/// # Errors
/// [`GuardError::Git`] for a step git fails.
pub async fn judge_run(
    git: &Git,
    rules: &Checks,
    base: &BranchName,
    from: &CommitId,
    to: &CommitId,
) -> Result<Vec<Bypassed>, GuardError> {
    if from == to {
        return Ok(Vec::new());
    }
    let merge_base = git
        .merge_base(&Revision::RemoteBranch(base.clone()), &Revision::Commit(to.clone()))
        .await
        .map_err(at(GuardStep::MergeBase))?;
    let round = git
        .range_commits(&merge_base, to)
        .await
        .map_err(at(GuardStep::Commits))?;
    let before_run = ancestors_of(&round, from);
    let mut found = Vec::new();
    for commit in &round {
        if before_run.contains(&commit.id) || commit.parents.len() != 1 {
            continue;
        }
        let behind = ancestors_of(&round, &commit.id);
        let earlier: Vec<_> = round
            .iter()
            .filter(|other| other.id != commit.id && behind.contains(&other.id))
            .cloned()
            .collect();
        let frozen = frozen_tests(rules, &earlier);
        let pending = PendingCommit {
            subject: &commit.subject,
            files: &commit.files,
        };
        if let Verdict::Refused(refusals) = judge_commit(rules, &frozen, &pending) {
            found.push(Bypassed {
                commit: commit.id.clone(),
                paths: refused_paths(&refusals),
            });
        }
    }
    Ok(found)
}

/// `start` and the commits of `round` it is reached from through parents: the ones that came before it.
fn ancestors_of(
    round: &[agent_core::decide::checks::CommitFacts],
    start: &CommitId,
) -> std::collections::BTreeSet<CommitId> {
    let mut seen = std::collections::BTreeSet::new();
    let mut open = vec![start.clone()];
    while let Some(id) = open.pop() {
        if !seen.insert(id.clone()) {
            continue;
        }
        if let Some(commit) = round.iter().find(|commit| commit.id == id) {
            open.extend(commit.parents.iter().cloned());
        }
    }
    seen
}

/// The paths a verdict names, each once, in the order of the refusals.
fn refused_paths(refusals: &[agent_core::decide::commit_guard::Refusal]) -> Vec<RepoPath> {
    use agent_core::decide::commit_guard::Refusal;
    let mut paths: Vec<RepoPath> = Vec::new();
    for refusal in refusals {
        let named: Vec<RepoPath> = match refusal {
            Refusal::FrozenTestEdited { path, .. } => vec![path.clone()],
            Refusal::TestFixTouchesOtherFiles { others } => others.clone(),
        };
        for path in named {
            if !paths.contains(&path) {
                paths.push(path);
            }
        }
    }
    paths
}
