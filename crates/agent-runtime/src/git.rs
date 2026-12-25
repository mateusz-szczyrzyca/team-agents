//! Typed git operations over the `git` command: worktrees, branches, merges without fast-forward, the state of the
//! tree, revisions and push.
//!
//! Every operation builds its argument vector from typed values (a [`BranchName`] cannot start with `-`, a
//! [`Revision`] is a branch, a commit or `HEAD`), runs `git` through the bounded capture of [`crate::process`] and
//! reads its answer into a type. What an operation reports as an answer (a merge that conflicts, a branch that does
//! not exist) is a value; everything else git refuses is a [`GitError`] with git's own message.
//!
//! The commit identity and the signing of a run belong to its [`Git`] handle and travel with every command as
//! environment and `-c` options: nothing is written to a git configuration file.

use std::collections::{BTreeMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::string::FromUtf8Error;
use std::time::Duration;

use agent_core::config::{AbsolutePath, EnvName, GitIdentity, InvalidValue, Secret};
use agent_core::decide::foreign_commits::BranchCommit;
use agent_core::ids::{AgentName, BranchName, InvalidBranchName};
use agent_core::repo_path::{InvalidRepoPath, RepoPath};
use agent_core::state::{CommitId, InvalidCommitId};
use tokio::process::Command;
use tracing::Instrument;

use crate::process::{CaptureError, CaptureLimits, Captured, ExitReport, PartialOutput, Stream, capture_feeding};

mod activity;
pub use activity::CommitTimeError;
mod base;
mod bring_over;
mod changes;
mod credentials;
mod findings;
pub use findings::ChangedFilesError;
mod delivery;
pub use delivery::{DeliveryGitError, DeliveryRead};
#[cfg(test)]
mod deadline_tests;
pub mod identity;
mod range;
mod release;
mod size;
mod snapshot;
pub mod task;
pub mod trusted;

#[cfg(test)]
#[path = "git/bound/tests.rs"]
mod bound_tests;

pub use bring_over::{BringOver, BringOverFailure, Merged, Written};
pub use changes::WorkChanges;
pub use range::{
    CheckedTip, CommitMessage, Foreign, ForeignCommit, ForeignMerge, OtherItem, OtherStage, RoundGitFacts,
    StagedAgainst,
};
pub use release::{CommitSubject, RevertOutcome};
pub use snapshot::{CheckpointSnapshot, ListedSnapshot, Snapshot, SnapshotOrigin};

/// How long a local git command may run before its group is killed.
const LOCAL_TIMEOUT: Duration = Duration::from_secs(120);

/// How long a command that talks to a remote may run.
const NETWORK_TIMEOUT: Duration = Duration::from_secs(600);

/// How many bytes of the output of a command are kept.
const MAX_OUTPUT_BYTES: u64 = 1 << 20;

/// How many characters of git's message an error carries.
const MAX_DIAGNOSTIC_CHARS: usize = 2048;

/// The remote branches are pushed to.
const REMOTE: &str = "origin";

/// Where the harness keeps, for each branch it put in review, the tip the reviewers were asked to look at.
const REVIEWED_REFS: &str = "refs/team-agents/reviewed";

/// What git says of a reference `origin` did not take because of the commits it has: not a fast-forward, or not the
/// commit a lease names. The messages are in one language, see [`Git::command`].
const REJECTED: &str = "[rejected]";

/// Where the harness keeps, for each branch it pushed, the tip it pushed last. A fetch does not move these references.
const PUBLISHED_REFS: &str = "refs/team-agents/published";

/// The commits an agent makes: who they are by, and the key that signs them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitIdentity {
    /// The name of the author and the committer.
    name: String,
    /// The e-mail of the author and the committer.
    email: String,
    /// The SSH private key that signs the commits; without one they are unsigned.
    signing_key: Option<AbsolutePath>,
}

impl CommitIdentity {
    /// An identity with the given name and e-mail.
    #[must_use]
    pub fn new(name: String, email: String, signing_key: Option<AbsolutePath>) -> Self {
        Self {
            name,
            email,
            signing_key,
        }
    }

    /// The identity `agent`'s commits have under the `[git]` section of the configuration.
    #[must_use]
    pub fn for_agent(config: &GitIdentity, agent: &AgentName) -> Self {
        Self::new(
            config.name.render(agent),
            config.email.render(agent),
            config.signing_key.clone(),
        )
    }

    /// The name of the author and the committer.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The e-mail of the author and the committer.
    #[must_use]
    pub fn email(&self) -> &str {
        &self.email
    }

    /// The SSH key the commits are signed with, when they are signed.
    #[must_use]
    pub fn signing_key(&self) -> Option<&AbsolutePath> {
        self.signing_key.as_ref()
    }
}

/// What a command may take: its time, and the bytes of its output that are kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GitLimits {
    /// The time of a command that works on the local repository.
    pub local_timeout: Duration,
    /// The time of a command that talks to a remote.
    pub network_timeout: Duration,
    /// The bytes kept of the output of a command; an answer longer than that is an error.
    pub max_output_bytes: u64,
    /// The most commits of a range that are read; a range with more is an error.
    pub max_commits: usize,
}

impl Default for GitLimits {
    fn default() -> Self {
        Self {
            local_timeout: LOCAL_TIMEOUT,
            network_timeout: NETWORK_TIMEOUT,
            max_output_bytes: MAX_OUTPUT_BYTES,
            max_commits: MAX_RANGE_COMMITS,
        }
    }
}

/// Most commits a range may have for its commits to be read: a round that has more is not checked.
const MAX_RANGE_COMMITS: usize = 500;

/// A point in the history that an operation starts from or asks about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Revision {
    /// What the checkout has out now.
    Head,
    /// The tip of a branch.
    Branch(BranchName),
    /// The tip a branch had on `origin` when it was last fetched.
    RemoteBranch(BranchName),
    /// A commit.
    Commit(CommitId),
    /// The tip of a branch the harness itself pushed to `origin` last: what a later push may write over.
    Published(BranchName),
    /// The tip of a branch the reviewers were last asked to look at.
    Reviewed(BranchName),
}

impl fmt::Display for Revision {
    /// The revision as git is given it; a branch is spelled out as its reference so that a tag of the same name
    /// cannot stand in for it.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Head => f.write_str("HEAD"),
            Self::Branch(branch) => write!(f, "refs/heads/{branch}"),
            Self::RemoteBranch(branch) => write!(f, "refs/remotes/{REMOTE}/{branch}"),
            Self::Commit(commit) => write!(f, "{commit}"),
            Self::Published(branch) => write!(f, "{PUBLISHED_REFS}/{branch}"),
            Self::Reviewed(branch) => write!(f, "{REVIEWED_REFS}/{branch}"),
        }
    }
}

/// What git was asked to do, for an error message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::Display)]
pub enum GitOperation {
    /// `git bundle create`.
    #[strum(serialize = "bundle create")]
    BundleCreate,
    /// `git bundle verify`.
    #[strum(serialize = "bundle verify")]
    BundleVerify,
    /// `git worktree add`.
    #[strum(serialize = "worktree add")]
    WorktreeAdd,
    /// `git worktree remove`.
    #[strum(serialize = "worktree remove")]
    WorktreeRemove,
    /// `git worktree prune`.
    #[strum(serialize = "worktree prune")]
    WorktreePrune,
    /// `git worktree list`.
    #[strum(serialize = "worktree list")]
    WorktreeList,
    /// `git branch <name>`.
    #[strum(serialize = "branch create")]
    BranchCreate,
    /// `git for-each-ref --contains HEAD refs/remotes/origin/`.
    #[strum(serialize = "remote contains")]
    RemoteContains,
    /// `git branch -d`.
    #[strum(serialize = "branch delete")]
    BranchDelete,
    /// `git rev-parse` of a revision.
    #[strum(serialize = "rev-parse")]
    RevParse,
    /// `git merge --no-ff`.
    #[strum(serialize = "merge")]
    Merge,
    /// `git merge --abort`.
    #[strum(serialize = "merge abort")]
    MergeAbort,
    /// `git rev-parse MERGE_HEAD`, to see whether a merge is waiting for its conflicts.
    #[strum(serialize = "merge state")]
    MergeState,
    /// `git status`.
    #[strum(serialize = "status")]
    Status,
    /// `git revert --quit` or `git cherry-pick --quit`, for a revert or cherry-pick that git has finished.
    #[strum(serialize = "pick quit")]
    PickQuit,
    /// `git push`.
    #[strum(serialize = "push")]
    Push,
    /// `git update-ref`.
    #[strum(serialize = "update-ref")]
    UpdateRef,
    /// `git rev-parse --git-path`, to find a file inside the repository's directory.
    #[strum(serialize = "git path")]
    GitPath,
    /// `git rev-parse --show-toplevel`, to find the root of a checkout.
    #[strum(serialize = "top level")]
    TopLevel,
    /// `git remote get-url origin`.
    #[strum(serialize = "origin url")]
    OriginUrl,
    /// `git switch -c`, to start a new branch in a worktree.
    #[strum(serialize = "switch")]
    Switch,
    /// `git merge-tree --write-tree`, to see what git makes of the parents of a merge.
    #[strum(serialize = "merge-tree")]
    MergeTree,
    /// `git merge-base --is-ancestor`.
    #[strum(serialize = "merge-base")]
    MergeBase,
    /// `git rev-list --parents`, to list the commits of a branch after a reviewed head.
    #[strum(serialize = "rev-list")]
    RevList,
    /// `git cherry`, to compare commits by their patches.
    #[strum(serialize = "cherry")]
    Cherry,
    /// `git fetch`.
    #[strum(serialize = "fetch")]
    Fetch,
    /// `git switch --detach`, to move a worktree to a commit.
    #[strum(serialize = "switch detach")]
    SwitchDetach,
    /// `git diff`, to list the files a range changed and the lines it added.
    #[strum(serialize = "diff")]
    Diff,
    /// `git log`, to list the commits of a range.
    #[strum(serialize = "log")]
    Log,
    /// `git diff-tree`, to list the files one commit changed.
    #[strum(serialize = "diff-tree")]
    DiffTree,
    /// `git diff-index`, to list the files the index changes against a commit.
    #[strum(serialize = "diff-index")]
    DiffIndex,
    /// `git read-tree`, to fill the scratch index of a read of the uncommitted changes.
    #[strum(serialize = "read-tree")]
    ReadTree,
    /// `git add`, to put the files of the worktree in the scratch index.
    #[strum(serialize = "add")]
    Add,
    /// `git config`, to discover extension commands that history must disable.
    #[strum(serialize = "config")]
    Config,
    /// `git show`, to read a file as a commit has it.
    #[strum(serialize = "show")]
    Show,
    /// `git ls-tree`, to list the files in a commit tree.
    #[strum(serialize = "ls-tree")]
    LsTree,
    /// `git write-tree`, to write the tree of the scratch index of a snapshot.
    #[strum(serialize = "write-tree")]
    WriteTree,
    /// `git commit-tree`, to write the commit that holds a snapshot.
    #[strum(serialize = "commit-tree")]
    CommitTree,
    /// `git for-each-ref`, to count the snapshots a task has.
    #[strum(serialize = "for-each-ref")]
    ForEachRef,
    /// `git ls-files`, to inspect the scratch index of a snapshot, or to see whether git tracks a path.
    #[strum(serialize = "ls-files")]
    LsFiles,
    /// `git hash-object`, to store a worktree file's bytes without attribute filters.
    #[strum(serialize = "hash-object")]
    HashObject,
    /// `git update-index`, to point a scratch index entry at its raw blob.
    #[strum(serialize = "update-index")]
    UpdateIndex,
    /// `git rm --cached`, to take a path out of the index and keep its file.
    #[strum(serialize = "rm --cached")]
    RmCached,
    /// `git commit`, of a change the harness makes itself.
    #[strum(serialize = "commit")]
    Commit,
    /// `git revert --no-commit`, to undo a commit of the harness in the tree.
    #[strum(serialize = "revert")]
    Revert,
    /// `git revert --abort`, to leave a revert that conflicted.
    #[strum(serialize = "revert abort")]
    RevertAbort,
    /// `git reset --hard`, to drop a revert whose commit failed.
    #[strum(serialize = "reset hard")]
    ResetHard,
    /// `git restore --staged --worktree`, to put files the harness wrote for a commit that failed back as `HEAD` has them.
    #[strum(serialize = "restore paths")]
    RestorePaths,
    /// `git symbolic-ref --quiet --short HEAD`, to see which branch a worktree has out.
    #[strum(serialize = "current branch")]
    CurrentBranch,
    /// `git switch <branch>`, to put a worktree on an existing branch.
    #[strum(serialize = "switch branch")]
    SwitchBranch,
    /// `git rev-parse <commit>^{tree}`, to read the tree hash of a commit.
    #[strum(serialize = "tree hash")]
    TreeHash,
    /// `git log -1 --format=...`, to read the metadata (tree, author, committer, message) of a commit.
    #[strum(serialize = "read commit metadata")]
    ReadCommitMetadata,
    /// `git update-ref refs/heads/<branch> <new> <old>` of a clean worktree, to move a branch (also a checked-out one)
    /// without losing uncommitted changes or a commit made since the branch was read.
    #[strum(serialize = "branch move clean")]
    BranchMoveIfTreeClean,
    /// `git rev-list --first-parent --reverse`, to list the commits on a first-parent line.
    #[strum(serialize = "first parent line")]
    FirstParentLine,
}

/// Why the scratch area of a read of the uncommitted changes cannot be made.
#[derive(Debug, thiserror::Error)]
pub enum ScratchError {
    /// A directory of it cannot be made.
    #[error("cannot make the scratch directory")]
    Make(#[source] std::io::Error),
    /// The name of an environment variable it sets is not valid.
    #[error("{name:?} is not a valid name of an environment variable")]
    Name {
        /// The name.
        name: &'static str,
        /// What is wrong with it.
        source: InvalidValue,
    },
    /// A path of it is not text, which an environment variable needs.
    #[error("the path {0:?} is not text")]
    NotText(PathBuf),
}

/// Why a git operation failed.
#[derive(Debug, thiserror::Error)]
pub enum GitError {
    /// Recorded worktree metadata failed the trusted boundary.
    #[error(transparent)]
    Boundary(#[from] trusted::BoundaryError),
    /// The command could not be run to its end: not started, over its time, or its output could not be read.
    #[error("cannot run git {operation}")]
    Run {
        /// What was asked.
        operation: GitOperation,
        /// Why the command did not run to its end.
        source: CaptureError,
    },
    /// Git refused: it ended with a failure.
    #[error("git {operation} failed with {exit:?}: {stderr}")]
    Failed {
        /// What was asked.
        operation: GitOperation,
        /// How git ended.
        exit: ExitReport,
        /// What git said, cut; invalid UTF-8 in it is replaced, because it is for a human to read.
        stderr: String,
    },
    /// `origin` did not take the branch: it has commits there that the harness did not push, so nothing was written
    /// over.
    #[error(
        "origin refused the push of {branch}: the branch has commits there that the harness did not push, or its \
         history was rewritten before the harness kept track of what it pushed; nothing was written over, a human \
         has to look at the branch (git said: {stderr})"
    )]
    PushRefused {
        /// The branch.
        branch: BranchName,
        /// What git said, cut.
        stderr: String,
    },
    /// The revision names no commit.
    #[error("the revision {revision:?} names no commit")]
    UnknownRevision {
        /// The revision as git was asked.
        revision: String,
    },
    /// The answer is longer than the bytes that are kept, so it cannot be read whole.
    #[error("the output of git {operation} is longer than {limit} bytes")]
    OutputTooLong {
        /// What was asked.
        operation: GitOperation,
        /// The bytes kept.
        limit: u64,
    },
    /// The answer is not UTF-8 text.
    #[error("the output of git {operation} is not UTF-8 text")]
    NotUtf8 {
        /// What was asked.
        operation: GitOperation,
        /// Where the bytes stop being UTF-8.
        source: FromUtf8Error,
    },
    /// The answer is not what git prints for this operation.
    #[error("git {operation} printed something unexpected: {output:?}")]
    Unexpected {
        /// What was asked.
        operation: GitOperation,
        /// What it printed, cut.
        output: String,
    },
    /// What git printed for a revision is not a commit ID.
    #[error("git {operation} did not print a commit ID")]
    NotACommit {
        /// What was asked.
        operation: GitOperation,
        /// Why the text is not a commit ID.
        source: InvalidCommitId,
    },
    /// What git printed for a branch is not a branch name.
    #[error("git {operation} did not print a branch name")]
    NotABranch {
        /// What was asked.
        operation: GitOperation,
        /// Why the text is not a branch name.
        source: InvalidBranchName,
    },
    /// What git printed for a directory is not an absolute path.
    #[error("git {operation} did not print an absolute path")]
    NotAPath {
        /// What was asked.
        operation: GitOperation,
        /// Why the text is not an absolute path.
        source: InvalidValue,
    },
    /// The two revisions have no commit in common.
    #[error("the revisions {first:?} and {second:?} have no merge base")]
    NoMergeBase {
        /// The first revision as git was asked.
        first: String,
        /// The second revision as git was asked.
        second: String,
    },
    /// The branch is not at the head a merge was made on: the requester committed meanwhile, and nothing was written.
    #[error("the branch is at {found}, not at {expected} the merge was made on")]
    HeadMoved {
        /// The head the merge was made on.
        expected: CommitId,
        /// The head the branch is at now.
        found: CommitId,
    },
    /// The range has more commits than are read.
    #[error("the range has more than {limit} commits")]
    TooManyCommits {
        /// The most commits that are read.
        limit: usize,
    },
    /// What git printed where a number was expected is not one.
    #[error("git {operation} printed {text:?} where a number was expected")]
    NotANumber {
        /// What was asked.
        operation: GitOperation,
        /// What it printed.
        text: String,
        /// Why the text is not a number.
        source: std::num::ParseIntError,
    },
    /// A path git printed is not a path of a repository's file.
    #[error("git {operation} printed a path that cannot be used")]
    NotARepoPath {
        /// What was asked.
        operation: GitOperation,
        /// Why the text is not a path.
        source: InvalidRepoPath,
    },
    /// A file that git keeps for the checkout could not be looked at, so it is not known whether the operation it
    /// belongs to is under way.
    #[error("cannot check whether git keeps {path:?} for {operation}")]
    PathCheck {
        /// What was asked.
        operation: GitOperation,
        /// The file that could not be looked at.
        path: PathBuf,
        /// Why the look failed.
        source: std::io::Error,
    },
    /// The scratch area of a read of the uncommitted changes cannot be made.
    #[error("cannot make the scratch area of a read of the uncommitted changes")]
    Scratch {
        /// What went wrong.
        source: ScratchError,
    },
    /// The message of a merge is empty.
    #[error("the message of a merge must not be empty")]
    EmptyMessage,
    /// A commit of chosen paths was asked for with no path: it would have staged the whole checkout.
    #[error("a commit of chosen paths needs at least one path")]
    NoPaths,
    /// A merge is already under way: it must be finished or aborted first.
    #[error("a merge is already in progress; resolve its conflicts or abort it first")]
    MergeInProgress,
    /// The worktree has uncommitted changes; a branch move that would lose them is refused.
    #[error("the worktree has uncommitted changes")]
    WorkTreeDirty,
}

/// The branch a new worktree has out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorktreeBranch {
    /// A new branch, made from `start`.
    New {
        /// The branch to create.
        branch: BranchName,
        /// Where it starts.
        start: Revision,
    },
    /// A branch that exists and is not out anywhere else.
    Existing(BranchName),
}

/// Whether a worktree is removed even when it has changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoveMode {
    /// Only a worktree without changes.
    Clean,
    /// Whatever is in it.
    Force,
}

/// Whether a branch is deleted even when it has commits no other branch has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeleteMode {
    /// Only a branch that is merged.
    Merged,
    /// Whatever is on it.
    Force,
}

/// How a merge ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeOutcome {
    /// A merge commit was made; this is the new `HEAD`.
    Merged {
        /// The merge commit.
        head: CommitId,
    },
    /// The branch had nothing the checkout does not have.
    AlreadyUpToDate,
    /// The changes collide; the merge waits in the tree for the conflicts to be resolved or for an abort.
    Conflicted,
}

/// Whether a merge is under way in a checkout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergeState {
    /// There is a merge waiting for its conflicts.
    InProgress,
    /// There is none.
    NotMerging,
}

/// One changed path in the tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusEntry {
    /// What the index says of the path (`M`, `A`, `D`, `R`, `?`, ...), as `git status --porcelain` writes it.
    pub index: char,
    /// What the working tree says of the path, in the same letters.
    pub worktree: char,
    /// The path, relative to the root of the checkout; for a rename, the new one.
    pub path: PathBuf,
}

/// What [`Git::untrack`] did with a path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Untracked {
    /// Git does not track the path: nothing was done.
    NotTracked,
    /// The path was in the index only: it was taken out of it, and no commit was needed.
    Unstaged,
    /// The path was committed: this commit, now `HEAD`, removes it from the branch; the file stays.
    Removed {
        /// The commit that removes the path.
        commit: CommitId,
    },
    /// Other changes are staged beside the path: nothing was done, so that no commit of the harness takes them.
    OtherChangesStaged,
}

/// Classification of commits by `git cherry`: own commits ('+' prefix) and equivalent commits ('-' prefix).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cherry {
    /// Commits whose patches are absent from upstream (`+`), oldest first.
    pub own: Vec<CommitId>,
    /// Commits whose patches have equivalents upstream (`-`), oldest first.
    pub equivalent: Vec<CommitId>,
}

impl Cherry {
    /// Whether upstream carries every compared patch, with at least one equivalent commit.
    #[must_use]
    pub fn carried(&self) -> bool {
        self.own.is_empty() && !self.equivalent.is_empty()
    }
}

/// Whether a checkout has changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TreeState {
    /// Nothing is changed or untracked.
    Clean,
    /// These paths are changed or untracked.
    Dirty(Vec<StatusEntry>),
}

/// Which multi-step operation git has under way in a checkout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickKind {
    /// A `git revert`: its `REVERT_HEAD` is there. Also reported when only the `sequencer` directory is left, which is
    /// what a multi-commit revert or cherry-pick leaves once its conflict was committed: git does not say which
    /// operation it was, and `git revert --quit` clears either.
    Revert,
    /// A `git cherry-pick` that stopped: its `CHERRY_PICK_HEAD` is there.
    CherryPick,
}

/// What [`Git::quit_finished_pick`] found and did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickCleared {
    /// Git had no revert or cherry-pick under way; nothing was run.
    Nothing,
    /// The operation was finished and git was told to quit it. The commits it made stay.
    Quit(PickKind),
    /// The operation is under way and the tree has changes: nothing was run, so the changes and the state are kept.
    Kept(PickKind),
}

/// How a [`Git`] handle binds to independently recorded worktree metadata.
#[derive(Debug, Clone)]
enum WorktreeBinding {
    /// Standalone repository or bare/common directory: normal Git discovery.
    Unbound,
    /// Bound to an already-loaded identity ([`Git::for_worktree`]).
    Bound(trusted::WorktreeGitIdentity),
    /// Deferred load from the daemon's protected record store ([`task::TaskGit::git`]).
    Deferred(task::DeferredTaskGit),
}

/// Git, run in one checkout with one identity.
///
/// With [`Git::for_worktree`] or [`task::TaskGit::git`], every operation that spawns Git can also return
/// [`GitError::Boundary`] if recorded metadata fails validation before or after the command.
#[derive(Debug, Clone)]
pub struct Git {
    /// The checkout (a repository or one of its worktrees) the commands run in.
    dir: AbsolutePath,
    /// Independently recorded metadata binding, checked before and after each command.
    binding: WorktreeBinding,
    /// The identity of the commits.
    identity: CommitIdentity,
    /// Daemon credential added to every network Git process; its helper matches only HTTPS github.com.
    github_token: Option<Secret>,
    /// Variables added to every command; shared until changed to keep cloned async handles small.
    env: std::sync::Arc<BTreeMap<EnvName, String>>,
    /// The bounds of a command.
    limits: GitLimits,
    /// Absolute end of a best-effort snapshot, shared by clones and scratch handles.
    deadline: Option<tokio::time::Instant>,
    /// Whether the configuration that the environment of this process gives git (`GIT_CONFIG_COUNT`,
    /// `GIT_CONFIG_PARAMETERS`) is kept or taken away: a run's `core.hooksPath` is not the repository's own.
    ambient_config: AmbientConfig,
}

/// Whether the configuration given to git in the environment reaches the commands of a [`Git`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AmbientConfig {
    /// It does: git reads what the process was given.
    Kept,
    /// It does not: only the files of the repository, the user and the machine count.
    Dropped,
}

/// The metadata of a commit needed to recreate it with [`Git::commit_tree_with_metadata`]:
/// the tree, the parents, the message and the author and committer identity with their dates and zones.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitMetadata {
    /// The tree hash of the commit.
    pub tree: CommitId,
    /// The parents of the commit, the first parent first; empty for a root commit, two or more for a merge.
    pub parents: Vec<CommitId>,
    /// The author's name.
    pub author_name: String,
    /// The author's e-mail.
    pub author_email: String,
    /// The author's date as `git log --date=raw` prints it: Unix seconds and the zone offset (`1700000000 +0530`).
    pub author_time: String,
    /// The committer's name.
    pub committer_name: String,
    /// The committer's e-mail.
    pub committer_email: String,
    /// The committer's date as `git log --date=raw` prints it: Unix seconds and the zone offset.
    pub committer_time: String,
    /// The full commit message.
    pub message: String,
}

impl Git {
    /// Git in `dir`, committing as `identity`.
    #[must_use]
    pub fn new(dir: AbsolutePath, identity: CommitIdentity) -> Self {
        Self {
            dir,
            binding: WorktreeBinding::Unbound,
            identity,
            github_token: None,
            env: std::sync::Arc::default(),
            limits: GitLimits::default(),
            deadline: None,
            ambient_config: AmbientConfig::Kept,
        }
    }

    /// Git bound to independently recorded worktree paths, committing as `commit`.
    ///
    /// Every spawned command checks metadata before and after execution and returns [`GitError::Boundary`]
    /// when it no longer describes the worktree or contains `config.worktree`. Commands use
    /// the recorded directories, disable fsmonitor and external diff, and retain system/global
    /// configuration and the common directory's hooks. A detected post-command change discards the result.
    /// These checks do not exclude replacement between validation and Git's own metadata reads.
    #[must_use]
    pub fn for_worktree(identity: trusted::WorktreeGitIdentity, commit: CommitIdentity) -> Self {
        let dir = identity.worktree.clone();
        Self {
            binding: WorktreeBinding::Bound(identity),
            ..Self::new(dir, commit)
        }
    }

    /// Git bound lazily to a daemon-recorded worktree or verification checkout.
    #[must_use]
    fn for_deferred_task(deferred: task::DeferredTaskGit, commit: CommitIdentity) -> Self {
        let dir = deferred.worktree.clone();
        Self {
            binding: WorktreeBinding::Deferred(deferred),
            ..Self::new(dir, commit)
        }
    }

    /// This handle, with the configuration that the environment gives git (`GIT_CONFIG_COUNT`, `GIT_CONFIG_PARAMETERS`)
    /// taken away from its commands, so that they answer what the repository itself says.
    #[must_use]
    pub fn without_ambient_config(mut self) -> Self {
        self.ambient_config = AmbientConfig::Dropped;
        self
    }

    /// The same, with `name` set to `value` in the environment of every command: a credential helper's variables, or
    /// a git configuration a test pins.
    #[must_use]
    pub fn with_env(mut self, name: EnvName, value: impl Into<String>) -> Self {
        std::sync::Arc::make_mut(&mut self.env).insert(name, value.into());
        self
    }

    /// The same, with other bounds.
    #[must_use]
    pub fn with_limits(mut self, limits: GitLimits) -> Self {
        self.limits = limits;
        self
    }

    /// Bounds all commands through this handle by one absolute snapshot deadline.
    #[must_use]
    pub fn with_deadline(mut self, deadline: tokio::time::Instant) -> Self {
        self.deadline = Some(deadline);
        self
    }

    /// The commit `revision` names.
    ///
    /// # Errors
    /// [`GitError::UnknownRevision`] when it names no commit; [`GitError::Run`], [`GitError::Failed`],
    /// [`GitError::OutputTooLong`], [`GitError::NotUtf8`] and [`GitError::Unexpected`].
    pub async fn rev_parse(&self, revision: &Revision) -> Result<CommitId, GitError> {
        let operation = GitOperation::RevParse;
        let spec = format!("{revision}^{{commit}}");
        let captured = self
            .run(
                operation,
                Reach::Local,
                &[
                    arg("rev-parse"),
                    arg("--verify"),
                    arg("--quiet"),
                    arg("--end-of-options"),
                    arg(&spec),
                ],
            )
            .await?;
        match captured.exit {
            ExitReport::Exited { code: 0 } => {}
            // With `--verify --quiet`, 1 is git's answer for a revision that names nothing.
            ExitReport::Exited { code: 1 } => {
                return Err(GitError::UnknownRevision {
                    revision: revision.to_string(),
                });
            }
            ExitReport::Exited { .. } | ExitReport::Signaled { .. } => return Err(failed(operation, &captured)),
        }
        let printed = text(operation, &captured.stdout)?;
        printed
            .trim_end()
            .parse()
            .map_err(|source| GitError::NotACommit { operation, source })
    }

    /// Resolves an abbreviated or full commit ID `text` to its full [`CommitId`], or `None` if it does not name a
    /// commit.
    ///
    /// # Errors
    /// [`GitError::Run`], [`GitError::Failed`], [`GitError::OutputTooLong`], [`GitError::NotUtf8`] and
    /// [`GitError::NotACommit`].
    pub async fn resolve_commit(&self, text_input: &str) -> Result<Option<CommitId>, GitError> {
        let operation = GitOperation::RevParse;
        let spec = format!("{text_input}^{{commit}}");
        let captured = self
            .run(
                operation,
                Reach::Local,
                &[
                    arg("rev-parse"),
                    arg("--verify"),
                    arg("--quiet"),
                    arg("--end-of-options"),
                    arg(&spec),
                ],
            )
            .await?;
        match captured.exit {
            ExitReport::Exited { code: 0 } => {
                let printed = text(operation, &captured.stdout)?;
                let id = printed
                    .trim_end()
                    .parse()
                    .map_err(|source| GitError::NotACommit { operation, source })?;
                Ok(Some(id))
            }
            ExitReport::Exited { code: 1 } => Ok(None),
            ExitReport::Exited { .. } | ExitReport::Signaled { .. } => Err(failed(operation, &captured)),
        }
    }

    /// The commits on the first-parent line from `tip` back to `reviewed`, oldest first, each with its parents: what a
    /// branch got after the head its reviewers approved. The commits a merged base brings in on the second parent are
    /// not listed; the merge itself is, with its parents.
    ///
    /// # Errors
    /// [`GitError::Failed`] when a revision names no commit; [`GitError::Run`]; [`GitError::NotACommit`].
    pub async fn commits_after(&self, reviewed: &CommitId, tip: &CommitId) -> Result<Vec<BranchCommit>, GitError> {
        let operation = GitOperation::RevList;
        let range = format!("{reviewed}..{tip}");
        let captured = self
            .run_ok(
                operation,
                Reach::Local,
                &[
                    arg("rev-list"),
                    arg("--reverse"),
                    arg("--parents"),
                    arg("--first-parent"),
                    arg(&range),
                ],
            )
            .await?;
        let printed = text(operation, &captured.stdout)?;
        printed
            .lines()
            .filter(|line| !line.is_empty())
            .map(|line| parse_commit_line(operation, line))
            .collect()
    }

    /// Whether `merge`, a commit with two parents, holds exactly what git merges of its parents by itself: a merge that
    /// carries a change of its own, a conflict resolution or an edited file, is not clean. A commit with another number
    /// of parents is not a merge and is not clean.
    ///
    /// # Errors
    /// [`GitError::Failed`] when git cannot merge the trees of the parents for another reason than a conflict, or a
    /// revision names no commit; [`GitError::Run`]; [`GitError::Unexpected`].
    pub async fn merge_is_clean(&self, merge: &BranchCommit) -> Result<bool, GitError> {
        let [first, second] = merge.parents.as_slice() else {
            return Ok(false);
        };
        let operation = GitOperation::MergeTree;
        let captured = self
            .run(
                operation,
                Reach::Local,
                &[
                    arg("merge-tree"),
                    arg("--write-tree"),
                    arg(first.as_str()),
                    arg(second.as_str()),
                ],
            )
            .await?;
        match captured.exit {
            ExitReport::Exited { code: 0 } => {}
            // Git answers 1 when the parents conflict: a merge of them cannot have been made without a resolution.
            ExitReport::Exited { code: 1 } => return Ok(false),
            ExitReport::Exited { .. } | ExitReport::Signaled { .. } => return Err(failed(operation, &captured)),
        }
        let printed = text(operation, &captured.stdout)?;
        let Some(made) = printed.lines().next() else {
            return Err(GitError::Unexpected {
                operation,
                output: printed,
            });
        };
        let tree = format!("{}^{{tree}}", merge.commit);
        let held = self
            .run_ok(
                GitOperation::RevParse,
                Reach::Local,
                &[arg("rev-parse"), arg("--verify"), arg(&tree)],
            )
            .await?;
        Ok(text(GitOperation::RevParse, &held.stdout)?.trim() == made.trim())
    }

    /// The tip of `branch`, or `None` when there is no such branch.
    ///
    /// # Errors
    /// The errors of [`Git::rev_parse`] other than an unknown revision.
    pub async fn branch_tip(&self, branch: &BranchName) -> Result<Option<CommitId>, GitError> {
        match self.rev_parse(&Revision::Branch(branch.clone())).await {
            Ok(tip) => Ok(Some(tip)),
            // A branch that does not exist is the answer, not a failure.
            Err(GitError::UnknownRevision { .. }) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Makes `branch` point at `start`.
    ///
    /// # Errors
    /// [`GitError::Failed`] when the branch exists or `start` is unknown; [`GitError::Run`].
    pub async fn branch_create(&self, branch: &BranchName, start: &Revision) -> Result<(), GitError> {
        let start = start.to_string();
        self.run_ok(
            GitOperation::BranchCreate,
            Reach::Local,
            &[arg("branch"), arg(branch.as_str()), arg(&start)],
        )
        .await
        .map(drop)
    }

    /// Creates or moves a branch to a commit without changing a checked-out branch.
    ///
    /// # Errors
    /// [`GitError::Failed`] when the branch is checked out or the commit is unknown;
    /// [`GitError::Run`] when Git cannot run.
    pub async fn branch_point(&self, branch: &BranchName, commit: &CommitId) -> Result<(), GitError> {
        self.run_ok(
            GitOperation::BranchCreate,
            Reach::Local,
            &[arg("branch"), arg("-f"), arg(branch.as_str()), arg(commit.as_str())],
        )
        .await
        .map(drop)
    }

    /// Moves `branch` to `commit` only when `branch` is not checked out in any worktree.
    ///
    /// Returns `true` when the branch was moved, or `false` when it was held by a worktree and left alone.
    ///
    /// # Errors
    /// [`GitError::NotABranch`] when git printed a branch reference that is not a valid branch name;
    /// [`GitError::NotUtf8`] when git printed non-UTF-8 output;
    /// [`GitError::Failed`]; [`GitError::Run`].
    pub async fn branch_point_if_unheld(&self, branch: &BranchName, commit: &CommitId) -> Result<bool, GitError> {
        let held = self.held_branches().await?;
        if held.contains(branch) {
            return Ok(false);
        }
        self.branch_point(branch, commit).await?;
        Ok(true)
    }

    /// Moves `branch` from where it is now to `commit`, but only when the worktree has no uncommitted changes.
    ///
    /// # Errors
    /// [`GitError::WorkTreeDirty`] when the worktree has changes;
    /// [`GitError::Run`], [`GitError::Failed`], [`GitError::OutputTooLong`] and [`GitError::Unexpected`].
    pub async fn branch_move_if_tree_clean(&self, branch: &BranchName, commit: &CommitId) -> Result<(), GitError> {
        let current = self.rev_parse(&Revision::Branch(branch.clone())).await?;
        self.branch_move_from_if_tree_clean(branch, &current, commit).await
    }

    /// Moves `branch` from `from` to `to`, but only when the worktree has no uncommitted changes and the branch is still
    /// at `from`.
    ///
    /// # Errors
    /// [`GitError::WorkTreeDirty`] when the worktree has changes; [`GitError::Failed`] when the branch is not at
    /// `from`; [`GitError::Run`], [`GitError::OutputTooLong`] and [`GitError::Unexpected`].
    pub async fn branch_move_from_if_tree_clean(
        &self,
        branch: &BranchName,
        from: &CommitId,
        to: &CommitId,
    ) -> Result<(), GitError> {
        match self.tree_state().await? {
            TreeState::Clean => {}
            TreeState::Dirty(_) => return Err(GitError::WorkTreeDirty),
        }
        // `git branch -f` refuses a branch checked out in a worktree, so the reference is moved directly. `from` is
        // given as the old value: a branch that moved since the caller read it is not overwritten. The index and the
        // files stay right only because the caller passes a commit with the tree of the clean worktree.
        self.run_ok(
            GitOperation::BranchMoveIfTreeClean,
            Reach::Local,
            &[
                arg("update-ref"),
                arg(&format!("refs/heads/{branch}")),
                arg(to.as_str()),
                arg(from.as_str()),
            ],
        )
        .await
        .map(drop)
    }

    /// The commits on the first-parent line of `tip` that `after` does not reach, oldest first; the whole line when
    /// `after` is `None`.
    ///
    /// # Errors
    /// [`GitError::Run`], [`GitError::Failed`], [`GitError::OutputTooLong`], [`GitError::NotUtf8`] and
    /// [`GitError::NotACommit`].
    pub async fn first_parent_line_after(
        &self,
        tip: &CommitId,
        after: Option<&CommitId>,
    ) -> Result<Vec<CommitId>, GitError> {
        let operation = GitOperation::FirstParentLine;
        let excluded = after.map(|commit| format!("^{commit}"));
        let mut args = vec![
            arg("rev-list"),
            arg("--first-parent"),
            arg("--reverse"),
            arg("--end-of-options"),
            arg(tip.as_str()),
        ];
        if let Some(excluded) = &excluded {
            args.push(arg(excluded));
        }
        let captured = self.run_ok(operation, Reach::Local, &args).await?;
        let printed = whole_text(operation, &captured.stdout, self.limits)?;
        printed
            .lines()
            .filter(|line| !line.is_empty())
            .map(|line| {
                line.trim_end()
                    .parse()
                    .map_err(|source| GitError::NotACommit { operation, source })
            })
            .collect()
    }

    /// The commits on the first-parent line of `commit`, oldest first: [`Git::first_parent_line_after`] with nothing left
    /// out.
    ///
    /// # Errors
    /// [`GitError::Run`], [`GitError::Failed`], [`GitError::OutputTooLong`], [`GitError::NotUtf8`] and
    /// [`GitError::NotACommit`].
    pub async fn first_parent_line(&self, commit: &CommitId) -> Result<Vec<CommitId>, GitError> {
        self.first_parent_line_after(commit, None).await
    }

    /// Lists every local branch of this repository, in the order git prints them.
    ///
    /// # Errors
    /// [`GitError::NotABranch`] when git printed a name that is not a valid branch name;
    /// [`GitError::NotUtf8`] when git printed non-UTF-8 output; [`GitError::Failed`]; [`GitError::Run`].
    pub async fn local_branches(&self) -> Result<Vec<BranchName>, GitError> {
        let operation = GitOperation::ForEachRef;
        let captured = self
            .run_ok(
                operation,
                Reach::Local,
                &[
                    arg("for-each-ref"),
                    arg("--format=%(refname:short)"),
                    arg("refs/heads/"),
                ],
            )
            .await?;
        let printed = text(operation, &captured.stdout)?;
        printed
            .lines()
            .map(|name| {
                name.parse()
                    .map_err(|source| GitError::NotABranch { operation, source })
            })
            .collect()
    }

    /// Lists all local branches currently checked out in any worktree of this repository.
    ///
    /// # Errors
    /// [`GitError::NotABranch`] when git printed a branch reference that is not a valid branch name;
    /// [`GitError::NotUtf8`] when git printed non-UTF-8 output;
    /// [`GitError::Failed`]; [`GitError::Run`].
    pub async fn held_branches(&self) -> Result<HashSet<BranchName>, GitError> {
        let operation = GitOperation::WorktreeList;
        let captured = self
            .run_ok(
                operation,
                Reach::Local,
                &[arg("worktree"), arg("list"), arg("--porcelain")],
            )
            .await?;
        let printed = text(operation, &captured.stdout)?;
        let mut held = HashSet::new();
        for line in printed.lines() {
            if let Some(branch_ref) = line.strip_prefix("branch refs/heads/") {
                let branch: BranchName = branch_ref
                    .parse()
                    .map_err(|source| GitError::NotABranch { operation, source })?;
                held.insert(branch);
            }
        }
        Ok(held)
    }

    /// Deletes `branch`.
    ///
    /// # Errors
    /// [`GitError::Failed`] when it does not exist, is out in a worktree, or (with [`DeleteMode::Merged`]) is not
    /// merged; [`GitError::Run`].
    pub async fn branch_delete(&self, branch: &BranchName, mode: DeleteMode) -> Result<(), GitError> {
        let flag = match mode {
            DeleteMode::Merged => "-d",
            DeleteMode::Force => "-D",
        };
        self.run_ok(
            GitOperation::BranchDelete,
            Reach::Local,
            &[arg("branch"), arg(flag), arg(branch.as_str())],
        )
        .await?;
        // A later branch of the same name is another branch: it may not be pushed over what this one was, and nobody
        // reviewed it.
        self.forget(&Revision::Published(branch.clone())).await?;
        self.forget(&Revision::Reviewed(branch.clone())).await
    }

    /// Writes the commits of `branches` into one bundle file at `file`, so that they can be fetched from it later.
    ///
    /// # Errors
    /// [`GitError::Failed`] when git refuses, for example a branch that does not exist; [`GitError::Run`].
    pub async fn bundle_create(&self, file: &AbsolutePath, branches: &[BranchName]) -> Result<(), GitError> {
        let refs: Vec<String> = branches
            .iter()
            .map(|branch| format!("refs/heads/{}", branch.as_str()))
            .collect();
        self.bundle_refs(file, &refs).await
    }

    /// Writes the commits that the full reference names in `refs` point at into one bundle file at `file`.
    ///
    /// # Errors
    /// [`GitError::Failed`] when git refuses, for example a reference that does not exist; [`GitError::Run`].
    pub async fn bundle_refs(&self, file: &AbsolutePath, refs: &[String]) -> Result<(), GitError> {
        let file = file.as_path().as_os_str();
        let mut args: Vec<&OsStr> = vec![arg("bundle"), arg("create"), file];
        args.extend(refs.iter().map(|reference| arg(reference)));
        self.run_ok(GitOperation::BundleCreate, Reach::Local, &args)
            .await
            .map(drop)
    }

    /// Checks that the bundle at `file` is whole and can be fetched from: git verifies its objects and its prerequisites.
    ///
    /// # Errors
    /// [`GitError::Failed`] when git says the bundle is not valid; [`GitError::Run`].
    pub async fn bundle_verify(&self, file: &AbsolutePath) -> Result<(), GitError> {
        let file = file.as_path().as_os_str();
        self.run_ok(
            GitOperation::BundleVerify,
            Reach::Local,
            &[arg("bundle"), arg("verify"), file],
        )
        .await
        .map(drop)
    }

    /// Makes the full reference `name` point at `commit`; the removal keeps a commit that no branch holds this way.
    ///
    /// # Errors
    /// [`GitError::Failed`] when git refuses the name; [`GitError::Run`].
    pub async fn set_ref(&self, name: &str, commit: &CommitId) -> Result<(), GitError> {
        self.run_ok(
            GitOperation::UpdateRef,
            Reach::Local,
            &[arg("update-ref"), arg(name), arg(commit.as_str())],
        )
        .await
        .map(drop)
    }

    /// Removes the full reference `name`.
    ///
    /// # Errors
    /// [`GitError::Failed`] when git refuses; [`GitError::Run`].
    pub async fn delete_ref(&self, name: &str) -> Result<(), GitError> {
        self.run_ok(
            GitOperation::UpdateRef,
            Reach::Local,
            &[arg("update-ref"), arg("-d"), arg(name)],
        )
        .await
        .map(drop)
    }

    /// Adds a worktree at `path` with `branch` out.
    ///
    /// # Errors
    /// [`GitError::Failed`] when the path is taken, the branch exists (for a new one) or is out elsewhere (for an
    /// existing one); [`GitError::Run`].
    pub async fn worktree_add(&self, path: &AbsolutePath, branch: &WorktreeBranch) -> Result<(), GitError> {
        let path = path.as_path().as_os_str();
        let captured = match branch {
            WorktreeBranch::New { branch, start } => {
                let start = start.to_string();
                self.run_ok(
                    GitOperation::WorktreeAdd,
                    Reach::Local,
                    &[
                        arg("worktree"),
                        arg("add"),
                        arg("-b"),
                        arg(branch.as_str()),
                        path,
                        arg(&start),
                    ],
                )
                .await?
            }
            WorktreeBranch::Existing(branch) => {
                self.run_ok(
                    GitOperation::WorktreeAdd,
                    Reach::Local,
                    &[arg("worktree"), arg("add"), path, arg(branch.as_str())],
                )
                .await?
            }
        };
        drop(captured);
        Ok(())
    }

    /// Adds a detached worktree at exactly `head`, independently of the source worktree's HEAD.
    ///
    /// # Errors
    /// [`GitError::Failed`] when git refuses the checkout; [`GitError::Run`].
    pub async fn worktree_add_detached(&self, path: &AbsolutePath, head: &CommitId) -> Result<(), GitError> {
        self.run_ok(
            GitOperation::WorktreeAdd,
            Reach::Local,
            &[
                arg("worktree"),
                arg("add"),
                arg("--detach"),
                path.as_path().as_os_str(),
                arg(head.as_str()),
            ],
        )
        .await
        .map(drop)
    }

    /// Removes the worktree at `path`.
    ///
    /// # Errors
    /// [`GitError::Failed`] when it is not a worktree, or has changes and `mode` is [`RemoveMode::Clean`];
    /// [`GitError::Run`].
    pub async fn worktree_remove(&self, path: &AbsolutePath, mode: RemoveMode) -> Result<(), GitError> {
        let path = path.as_path().as_os_str();
        let args: &[&OsStr] = match mode {
            RemoveMode::Clean => &[arg("worktree"), arg("remove"), path],
            RemoveMode::Force => &[arg("worktree"), arg("remove"), arg("--force"), path],
        };
        self.run_ok(GitOperation::WorktreeRemove, Reach::Local, args)
            .await
            .map(drop)
    }

    /// Prunes stale worktree administrative entries whose checkout directories are already gone.
    ///
    /// # Errors
    /// [`GitError::Run`], [`GitError::Failed`], [`GitError::OutputTooLong`], or [`GitError::Boundary`].
    pub async fn worktree_prune(&self) -> Result<(), GitError> {
        self.run_ok(
            GitOperation::WorktreePrune,
            Reach::Local,
            &[arg("worktree"), arg("prune")],
        )
        .await
        .map(drop)
    }

    /// Whether a fetched branch of `origin` contains the checkout's entire committed history.
    ///
    /// # Errors
    /// [`GitError::Run`], [`GitError::Failed`] and [`GitError::OutputTooLong`].
    pub async fn head_on_origin(&self) -> Result<bool, GitError> {
        let operation = GitOperation::RemoteContains;
        let captured = self
            .run_ok(
                operation,
                Reach::Local,
                &[
                    arg("for-each-ref"),
                    arg("--contains=HEAD"),
                    arg("--format=%(refname)"),
                    arg("refs/remotes/origin/"),
                ],
            )
            .await?;
        Ok(!whole(operation, &captured.stdout, self.limits)?.is_empty())
    }

    /// Whether the checkout has changes, and which.
    ///
    /// # Errors
    /// [`GitError::Run`], [`GitError::Failed`], [`GitError::OutputTooLong`] and [`GitError::Unexpected`].
    pub async fn tree_state(&self) -> Result<TreeState, GitError> {
        let operation = GitOperation::Status;
        let captured = self
            .run_ok(
                operation,
                Reach::Local,
                &[
                    arg("--no-optional-locks"),
                    arg("status"),
                    arg("--porcelain=v1"),
                    arg("-z"),
                    arg("--untracked-files=all"),
                ],
            )
            .await?;
        let entries = parse_status(operation, whole(operation, &captured.stdout, self.limits)?)?;
        Ok(if entries.is_empty() {
            TreeState::Clean
        } else {
            TreeState::Dirty(entries)
        })
    }

    /// Whether a merge is under way.
    ///
    /// # Errors
    /// [`GitError::Run`] and [`GitError::Failed`].
    pub async fn merge_state(&self) -> Result<MergeState, GitError> {
        let operation = GitOperation::MergeState;
        let captured = self
            .run(
                operation,
                Reach::Local,
                &[arg("rev-parse"), arg("-q"), arg("--verify"), arg("MERGE_HEAD")],
            )
            .await?;
        match captured.exit {
            ExitReport::Exited { code: 0 } => Ok(MergeState::InProgress),
            // With `-q --verify`, 1 is git's answer for a reference that does not exist.
            ExitReport::Exited { code: 1 } => Ok(MergeState::NotMerging),
            ExitReport::Exited { .. } | ExitReport::Signaled { .. } => Err(failed(operation, &captured)),
        }
    }

    /// Merges `branch` into what the checkout has out, always with a merge commit (no fast-forward), made with
    /// `message` and the identity of this handle.
    ///
    /// A merge that conflicts is an answer, [`MergeOutcome::Conflicted`]: it stays in the tree.
    ///
    /// # Errors
    /// [`GitError::EmptyMessage`]; [`GitError::MergeInProgress`] while another merge waits for its conflicts;
    /// [`GitError::Failed`] when git refuses without a conflict (an unknown branch, a
    /// dirty tree that the merge would overwrite); [`GitError::Run`] and the errors of [`Git::rev_parse`].
    pub async fn merge_no_ff(&self, branch: &BranchName, message: &str) -> Result<MergeOutcome, GitError> {
        self.merge_revision_no_ff(&Revision::Branch(branch.clone()), message)
            .await
    }

    /// Merges the tip `branch` had on `origin` when it was last fetched, with a merge commit, like
    /// [`Git::merge_no_ff`]: the base a pull request is brought up to is the one `origin` has, not the local branch.
    ///
    /// # Errors
    /// The errors of [`Git::merge_no_ff`].
    pub async fn merge_remote_no_ff(&self, branch: &BranchName, message: &str) -> Result<MergeOutcome, GitError> {
        self.merge_revision_no_ff(&Revision::RemoteBranch(branch.clone()), message)
            .await
    }

    /// Merges `source`, a revision of this repository, into what the checkout has out; see [`Git::merge_no_ff`].
    ///
    /// # Errors
    /// The errors of [`Git::merge_no_ff`].
    pub async fn merge_revision_no_ff(&self, source: &Revision, message: &str) -> Result<MergeOutcome, GitError> {
        if message.trim().is_empty() {
            return Err(GitError::EmptyMessage);
        }
        // Git refuses a merge while one waits, and `MERGE_HEAD` is then still there: ask first, or the refusal
        // below would be taken for a conflict of this merge.
        if self.merge_state().await? == MergeState::InProgress {
            return Err(GitError::MergeInProgress);
        }
        let before = self.rev_parse(&Revision::Head).await?;
        let target = source.to_string();
        let captured = self
            .run(
                GitOperation::Merge,
                Reach::Local,
                &[
                    arg("merge"),
                    arg("--no-ff"),
                    arg("--no-edit"),
                    arg("-m"),
                    arg(message),
                    arg(&target),
                ],
            )
            .await?;
        if captured.exit.succeeded() {
            let after = self.rev_parse(&Revision::Head).await?;
            return Ok(if after == before {
                MergeOutcome::AlreadyUpToDate
            } else {
                MergeOutcome::Merged { head: after }
            });
        }
        match self.merge_state().await? {
            MergeState::InProgress => Ok(MergeOutcome::Conflicted),
            MergeState::NotMerging => Err(failed(GitOperation::Merge, &captured)),
        }
    }

    /// Abandons the merge that is under way and restores the tree.
    ///
    /// # Errors
    /// [`GitError::Failed`] when no merge is under way; [`GitError::Run`].
    pub async fn merge_abort(&self) -> Result<(), GitError> {
        self.run_ok(GitOperation::MergeAbort, Reach::Local, &[arg("merge"), arg("--abort")])
            .await
            .map(drop)
    }

    /// Pushes `branch` to `origin` and makes it the branch's upstream.
    ///
    /// A branch whose history was rewritten since the harness pushed it is written over what the harness pushed, and
    /// over nothing else: when `origin` has it at another commit, the push is refused.
    ///
    /// # Errors
    /// [`GitError::PushRefused`] when `origin` has commits of the branch the harness did not push;
    /// [`GitError::Failed`] when there is no `origin` or the credentials fail; [`GitError::UnknownRevision`] when
    /// there is no such branch; [`GitError::Run`], for example when the command ran over its time.
    pub async fn push(&self, branch: &BranchName) -> Result<(), GitError> {
        let operation = GitOperation::Push;
        let tip = self.rev_parse(&Revision::Branch(branch.clone())).await?;
        let reference = format!("refs/heads/{branch}:refs/heads/{branch}");
        // The lease names the commit `origin` must still have: git writes over that one and over no other.
        let lease = self
            .rewritten_since_pushed(branch, &tip)
            .await?
            .map(|pushed| format!("--force-with-lease=refs/heads/{branch}:{pushed}"));
        let mut args = vec![arg("push"), arg("--set-upstream")];
        if let Some(lease) = &lease {
            args.push(arg(lease));
        }
        args.extend([arg(REMOTE), arg(&reference)]);
        let captured = self.run(operation, Reach::Network, &args).await?;
        if captured.exit != (ExitReport::Exited { code: 0 }) {
            let error = failed(operation, &captured);
            return Err(match error {
                GitError::Failed { stderr, .. } if stderr.contains(REJECTED) => GitError::PushRefused {
                    branch: branch.clone(),
                    stderr,
                },
                other => other,
            });
        }
        self.keep(&Revision::Published(branch.clone()), &tip).await
    }

    /// Pushes `commit` directly to `branch` on `origin`.
    ///
    /// # Errors
    /// [`GitError::PushRefused`] when `origin` has commits of the branch the harness did not push;
    /// [`GitError::Failed`] when there is no `origin` or the credentials fail; [`GitError::Run`].
    pub async fn push_commit(&self, branch: &BranchName, commit: &CommitId) -> Result<(), GitError> {
        let operation = GitOperation::Push;
        let reference = format!("{commit}:refs/heads/{branch}");
        let args = [arg("push"), arg(REMOTE), arg(&reference)];
        let captured = self.run(operation, Reach::Network, &args).await?;
        if captured.exit != (ExitReport::Exited { code: 0 }) {
            let error = failed(operation, &captured);
            return Err(match error {
                GitError::Failed { stderr, .. } if stderr.contains(REJECTED) => GitError::PushRefused {
                    branch: branch.clone(),
                    stderr,
                },
                other => other,
            });
        }
        self.keep(&Revision::Published(branch.clone()), commit).await
    }

    /// Takes `tip` as pushed by the harness: `origin` has it on `branch` already, whoever pushed it there, and it is
    /// the commit the harness was about to push.
    ///
    /// # Errors
    /// [`GitError::Failed`] when `tip` is no commit of the repository; [`GitError::Run`].
    pub async fn adopt_pushed(&self, branch: &BranchName, tip: &CommitId) -> Result<(), GitError> {
        self.keep(&Revision::Published(branch.clone()), tip).await
    }

    /// Keeps `tip` as what the reviewers of `branch` were asked to look at.
    ///
    /// # Errors
    /// [`GitError::Failed`] when `tip` is no commit of the repository; [`GitError::Run`].
    pub async fn record_reviewed(&self, branch: &BranchName, tip: &CommitId) -> Result<(), GitError> {
        self.keep(&Revision::Reviewed(branch.clone()), tip).await
    }

    /// The tip of `branch` the reviewers were last asked to look at; `None` when the harness kept none.
    ///
    /// # Errors
    /// The errors of [`Git::rev_parse`] other than an unknown revision.
    pub async fn reviewed_tip(&self, branch: &BranchName) -> Result<Option<CommitId>, GitError> {
        match self.rev_parse(&Revision::Reviewed(branch.clone())).await {
            Ok(tip) => Ok(Some(tip)),
            // A branch that was not in review under this harness is the answer, not a failure.
            Err(GitError::UnknownRevision { .. }) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Makes `reference`, a reference of the harness, point at `tip`.
    async fn keep(&self, reference: &Revision, tip: &CommitId) -> Result<(), GitError> {
        let reference = reference.to_string();
        self.run_ok(
            GitOperation::UpdateRef,
            Reach::Local,
            &[arg("update-ref"), arg(&reference), arg(tip.as_str())],
        )
        .await
        .map(drop)
    }

    /// Removes `reference`, a reference of the harness; one that is not there is removed already.
    async fn forget(&self, reference: &Revision) -> Result<(), GitError> {
        let reference = reference.to_string();
        self.run_ok(
            GitOperation::UpdateRef,
            Reach::Local,
            &[arg("update-ref"), arg("-d"), arg(&reference)],
        )
        .await
        .map(drop)
    }

    /// The tip the harness pushed of `branch` last, when `tip` does not continue it: the history was rewritten since.
    async fn rewritten_since_pushed(&self, branch: &BranchName, tip: &CommitId) -> Result<Option<CommitId>, GitError> {
        let pushed = match self.rev_parse(&Revision::Published(branch.clone())).await {
            Ok(pushed) => pushed,
            // A branch the harness has not pushed is pushed as it is: `origin` refuses what is no fast-forward.
            Err(GitError::UnknownRevision { .. }) => return Ok(None),
            Err(error) => return Err(error),
        };
        let continues = self
            .is_ancestor(&Revision::Commit(pushed.clone()), &Revision::Commit(tip.clone()))
            .await?;
        Ok((!continues).then_some(pushed))
    }

    /// The git directory that every worktree of this checkout's repository shares, as an absolute path: what tells
    /// that two checkouts are of one repository.
    ///
    /// # Errors
    /// [`GitError::Failed`] when the directory is no repository; [`GitError::Run`], [`GitError::OutputTooLong`] and
    /// [`GitError::NotUtf8`].
    pub async fn common_dir(&self) -> Result<PathBuf, GitError> {
        let operation = GitOperation::GitPath;
        let captured = self
            .run_ok(
                operation,
                Reach::Local,
                &[arg("rev-parse"), arg("--path-format=absolute"), arg("--git-common-dir")],
            )
            .await?;
        Ok(PathBuf::from(text(operation, &captured.stdout)?.trim_end()))
    }

    /// The git directory of this specific checkout or linked worktree, as an absolute path.
    ///
    /// For a linked worktree this points to `<common_dir>/worktrees/<name>`, distinct from [`Git::common_dir`].
    ///
    /// # Errors
    /// [`GitError::Failed`] when the directory is no repository; [`GitError::Run`], [`GitError::OutputTooLong`] and
    /// [`GitError::NotUtf8`].
    pub async fn git_dir(&self) -> Result<PathBuf, GitError> {
        let operation = GitOperation::GitPath;
        let captured = self
            .run_ok(
                operation,
                Reach::Local,
                &[arg("rev-parse"), arg("--path-format=absolute"), arg("--git-dir")],
            )
            .await?;
        Ok(PathBuf::from(text(operation, &captured.stdout)?.trim_end()))
    }

    /// Where git keeps `name` for this checkout: a file of its own directory (`MERGE_HEAD`, `rebase-merge`) or of the
    /// repository's shared one (`hooks`, `info/exclude`).
    ///
    /// # Errors
    /// [`GitError::Failed`] when the directory is no repository; [`GitError::Run`], [`GitError::OutputTooLong`] and
    /// [`GitError::NotUtf8`].
    pub async fn git_path(&self, name: &str) -> Result<PathBuf, GitError> {
        let operation = GitOperation::GitPath;
        let captured = self
            .run_ok(
                operation,
                Reach::Local,
                &[arg("rev-parse"), arg("--git-path"), arg(name)],
            )
            .await?;
        let printed = text(operation, &captured.stdout)?;
        // In the main checkout git prints the path relative to the directory it ran in; `join` keeps an absolute one.
        Ok(self.dir.as_path().join(printed.trim_end()))
    }

    /// The file `info/exclude` that keeps paths out of git for every worktree of the repository.
    ///
    /// # Errors
    /// [`GitError::Failed`] when the directory is no repository; [`GitError::Run`], [`GitError::OutputTooLong`] and
    /// [`GitError::NotUtf8`].
    pub async fn info_exclude_file(&self) -> Result<PathBuf, GitError> {
        let operation = GitOperation::GitPath;
        let captured = self
            .run_ok(
                operation,
                Reach::Local,
                &[arg("rev-parse"), arg("--git-path"), arg("info/exclude")],
            )
            .await?;
        let printed = text(operation, &captured.stdout)?;
        // In the main checkout git prints the path relative to the directory it ran in; `join` keeps an absolute one.
        Ok(self.dir.as_path().join(printed.trim_end()))
    }

    /// Whether the commit `revision` names has `path` in its tree.
    ///
    /// # Errors
    /// [`GitError::UnknownRevision`] when `revision` names no commit; [`GitError::Run`], [`GitError::Failed`],
    /// [`GitError::OutputTooLong`] and [`GitError::NotUtf8`].
    pub async fn tracks(&self, revision: &Revision, path: &RepoPath) -> Result<bool, GitError> {
        let commit = self.rev_parse(revision).await?.to_string();
        let operation = GitOperation::LsTree;
        let captured = self
            .run_ok(
                operation,
                Reach::Local,
                &[arg("ls-tree"), arg("-z"), arg(&commit), arg("--"), arg(path.as_str())],
            )
            .await?;
        let printed = text(operation, &captured.stdout)?;
        // `mode type object<TAB>path`, one entry for the path: a file is a blob, a directory a tree.
        Ok(printed
            .split('\0')
            .filter_map(|entry| entry.split_once('\t'))
            .any(|(head, name)| name == path.as_str() && head.split(' ').nth(1) == Some("blob")))
    }

    /// Takes `path` out of git in this checkout and keeps its file: out of the index, and out of the branch with a
    /// commit of `message` when the path was committed. A checkout with other changes staged is left as it is.
    ///
    /// # Errors
    /// [`GitError::EmptyMessage`]; [`GitError::Failed`] when git refuses (no repository, a commit that cannot be
    /// made); [`GitError::Run`], [`GitError::OutputTooLong`], [`GitError::NotUtf8`] and the errors of
    /// [`Git::rev_parse`].
    pub async fn untrack(&self, path: &RepoPath, message: &str) -> Result<Untracked, GitError> {
        if message.trim().is_empty() {
            return Err(GitError::EmptyMessage);
        }
        // A literal pathspec: a `*` or `?` in the path is a character of the name, not a pattern.
        let spec = format!(":(literal){}", path.as_str());
        let listed = self
            .names(
                GitOperation::LsFiles,
                &[arg("ls-files"), arg("-z"), arg("--cached"), arg("--"), arg(&spec)],
            )
            .await?;
        if listed.is_empty() {
            return Ok(Untracked::NotTracked);
        }
        let staged = self.staged_names().await?;
        if staged.iter().any(|name| name != path.as_str()) {
            return Ok(Untracked::OtherChangesStaged);
        }
        self.run_ok(
            GitOperation::RmCached,
            Reach::Local,
            &[arg("rm"), arg("--cached"), arg("--quiet"), arg("--"), arg(&spec)],
        )
        .await?;
        // What is staged now is the path's removal from `HEAD`: nothing when it was in the index only.
        if self.staged_names().await?.is_empty() {
            return Ok(Untracked::Unstaged);
        }
        self.run_ok(
            GitOperation::Commit,
            Reach::Local,
            &[
                arg("commit"),
                arg("--quiet"),
                arg("--no-verify"),
                arg("-m"),
                arg(message),
            ],
        )
        .await?;
        let commit = self.rev_parse(&Revision::Head).await?;
        Ok(Untracked::Removed { commit })
    }

    /// The paths of the index that differ from `HEAD`.
    async fn staged_names(&self) -> Result<Vec<String>, GitError> {
        self.names(
            GitOperation::Diff,
            &[arg("diff"), arg("--cached"), arg("--name-only"), arg("-z")],
        )
        .await
    }

    /// The NUL-separated names `args` print.
    async fn names(&self, operation: GitOperation, args: &[&OsStr]) -> Result<Vec<String>, GitError> {
        let captured = self.run_ok(operation, Reach::Local, args).await?;
        let printed = text(operation, &captured.stdout)?;
        Ok(printed
            .split('\0')
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .collect())
    }

    /// The root directory of the checkout this handle runs in, from whatever directory of it.
    ///
    /// # Errors
    /// [`GitError::Failed`] when the directory is in no repository; [`GitError::Run`], [`GitError::OutputTooLong`],
    /// [`GitError::NotUtf8`] and [`GitError::Unexpected`].
    pub async fn toplevel(&self) -> Result<AbsolutePath, GitError> {
        let operation = GitOperation::TopLevel;
        let captured = self
            .run_ok(operation, Reach::Local, &[arg("rev-parse"), arg("--show-toplevel")])
            .await?;
        whole(operation, &captured.stdout, self.limits)?;
        let printed = text(operation, &captured.stdout)?;
        printed
            .trim_end()
            .parse()
            .map_err(|source| GitError::NotAPath { operation, source })
    }

    /// The URL of the remote `origin`.
    ///
    /// # Errors
    /// [`GitError::Failed`] when the repository has no `origin`; [`GitError::Run`], [`GitError::OutputTooLong`] and
    /// [`GitError::NotUtf8`].
    pub async fn origin_url(&self) -> Result<String, GitError> {
        let operation = GitOperation::OriginUrl;
        let captured = self
            .run_ok(operation, Reach::Local, &[arg("remote"), arg("get-url"), arg(REMOTE)])
            .await?;
        whole(operation, &captured.stdout, self.limits)?;
        let printed = text(operation, &captured.stdout)?;
        Ok(printed.trim_end().to_owned())
    }

    /// Makes `branch` from `start` and checks it out in this handle's worktree.
    ///
    /// # Errors
    /// [`GitError::Failed`] when the branch exists, `start` is unknown, or changes in the tree would be lost;
    /// [`GitError::Run`].
    pub async fn switch_new_branch(&self, branch: &BranchName, start: &Revision) -> Result<(), GitError> {
        let start = start.to_string();
        self.run_ok(
            GitOperation::Switch,
            Reach::Local,
            &[arg("switch"), arg("-c"), arg(branch.as_str()), arg(&start)],
        )
        .await
        .map(drop)
    }

    /// Clears a revert or cherry-pick that git has finished, so that the checkout can switch branches again. Only a
    /// clean tree is touched: with changes, nothing runs and the state is kept. Never aborts, because an abort would
    /// drop the commits and changes of the operation.
    ///
    /// # Errors
    /// [`GitError::Run`], [`GitError::Failed`], [`GitError::PathCheck`] and the errors of [`Git::tree_state`].
    pub async fn quit_finished_pick(&self) -> Result<PickCleared, GitError> {
        self.quit_pick(false).await
    }

    /// Clears a revert or cherry-pick that git has finished, as [`Git::quit_finished_pick`] does, when no tracked file
    /// has a change: files git does not track or ignores, which the agents' tools leave behind, do not keep the state.
    /// `--quit` touches neither the tree nor those files. Never aborts.
    ///
    /// # Errors
    /// The errors of [`Git::quit_finished_pick`].
    pub async fn quit_finished_pick_beside_untracked(&self) -> Result<PickCleared, GitError> {
        self.quit_pick(true).await
    }

    /// Quits a finished revert or cherry-pick on a tree without changes; with `untracked_aside`, untracked and ignored
    /// files are not changes.
    async fn quit_pick(&self, untracked_aside: bool) -> Result<PickCleared, GitError> {
        let Some(kind) = self.pick_under_way().await? else {
            return Ok(PickCleared::Nothing);
        };
        let changed = match self.tree_state().await? {
            TreeState::Clean => false,
            TreeState::Dirty(entries) => {
                !untracked_aside
                    || !entries
                        .iter()
                        .all(|entry| matches!(entry.index, '?' | '!') && matches!(entry.worktree, '?' | '!'))
            }
        };
        if changed {
            return Ok(PickCleared::Kept(kind));
        }
        let verb = match kind {
            PickKind::Revert => "revert",
            PickKind::CherryPick => "cherry-pick",
        };
        self.run_ok(GitOperation::PickQuit, Reach::Local, &[arg(verb), arg("--quit")])
            .await?;
        Ok(PickCleared::Quit(kind))
    }

    /// Which revert or cherry-pick git has under way, found by the files git keeps for it: `REVERT_HEAD`,
    /// `CHERRY_PICK_HEAD`, then the `sequencer` directory, which is what a multi-commit revert leaves once its
    /// conflict was committed.
    async fn pick_under_way(&self) -> Result<Option<PickKind>, GitError> {
        if self.git_file_exists("REVERT_HEAD").await? {
            return Ok(Some(PickKind::Revert));
        }
        if self.git_file_exists("CHERRY_PICK_HEAD").await? {
            return Ok(Some(PickKind::CherryPick));
        }
        if self.git_file_exists("sequencer").await? {
            return Ok(Some(PickKind::Revert));
        }
        Ok(None)
    }

    /// Whether git keeps `name` for this checkout. A file that cannot be looked at is an error, not an absent file:
    /// treating it as absent would let a revert in progress be taken for none.
    async fn git_file_exists(&self, name: &str) -> Result<bool, GitError> {
        let path = self.git_path(name).await?;
        match tokio::fs::try_exists(&path).await {
            Ok(found) => Ok(found),
            Err(source) => Err(GitError::PathCheck {
                operation: GitOperation::GitPath,
                path,
                source,
            }),
        }
    }

    /// The branch this handle's worktree has out, or `None` on a detached HEAD.
    ///
    /// # Errors
    /// [`GitError::Failed`]; [`GitError::NotABranch`]; [`GitError::NotUtf8`]; [`GitError::Run`].
    pub async fn current_branch(&self) -> Result<Option<BranchName>, GitError> {
        let operation = GitOperation::CurrentBranch;
        let captured = self
            .run(
                operation,
                Reach::Local,
                &[arg("symbolic-ref"), arg("--quiet"), arg("--short"), arg("HEAD")],
            )
            .await?;
        match captured.exit {
            ExitReport::Exited { code: 0 } => {
                let printed = text(operation, &captured.stdout)?;
                printed
                    .trim()
                    .parse()
                    .map(Some)
                    .map_err(|source| GitError::NotABranch { operation, source })
            }
            // With `--quiet`, 1 and no output is git's answer for a HEAD that is not a branch.
            ExitReport::Exited { code: 1 } if captured.stderr.bytes.is_empty() => Ok(None),
            ExitReport::Exited { .. } | ExitReport::Signaled { .. } => Err(failed(operation, &captured)),
        }
    }

    /// Checks out the existing `branch` in this handle's worktree, keeping the changes of the tree.
    ///
    /// # Errors
    /// [`GitError::Failed`] when the branch does not exist or changes in the tree would be lost; [`GitError::Run`].
    pub async fn switch_branch(&self, branch: &BranchName) -> Result<(), GitError> {
        self.run_ok(
            GitOperation::SwitchBranch,
            Reach::Local,
            &[arg("switch"), arg(branch.as_str())],
        )
        .await
        .map(drop)
    }

    /// Whether `ancestor` is part of the history of `descendant`; a commit is part of its own history.
    ///
    /// # Errors
    /// [`GitError::Failed`] when a revision names no commit; [`GitError::Run`].
    pub async fn is_ancestor(&self, ancestor: &Revision, descendant: &Revision) -> Result<bool, GitError> {
        let operation = GitOperation::MergeBase;
        let (ancestor, descendant) = (ancestor.to_string(), descendant.to_string());
        let captured = self
            .run(
                operation,
                Reach::Local,
                &[
                    arg("merge-base"),
                    arg("--is-ancestor"),
                    arg(&ancestor),
                    arg(&descendant),
                ],
            )
            .await?;
        match captured.exit {
            ExitReport::Exited { code: 0 } => Ok(true),
            // With `--is-ancestor`, 1 is git's answer for a commit that is not part of the history.
            ExitReport::Exited { code: 1 } => Ok(false),
            ExitReport::Exited { .. } | ExitReport::Signaled { .. } => Err(failed(operation, &captured)),
        }
    }

    /// Whether `commit` is on the first-parent history of `base`, including the base itself.
    ///
    /// # Errors
    /// Returns [`GitError::Run`] or [`GitError::Failed`] when git cannot list the base history,
    /// or [`GitError::OutputTooLong`] when the history exceeds the capture limit.
    pub async fn on_first_parent_line(&self, base: &Revision, commit: &CommitId) -> Result<bool, GitError> {
        let operation = GitOperation::RevList;
        let captured = self
            .run_ok(
                operation,
                Reach::Local,
                &[arg("rev-list"), arg("--first-parent"), arg(&base.to_string())],
            )
            .await?;
        Ok(whole(operation, &captured.stdout, self.limits)?
            .split(|byte| *byte == b'\n')
            .any(|line| line == commit.as_str().as_bytes()))
    }

    /// Compares the patches of `head` with `upstream`, in oldest-first commit order.
    ///
    /// # Errors
    /// Returns [`GitError::Run`] or [`GitError::Failed`] when git cannot compare the revisions;
    /// [`GitError::OutputTooLong`], [`GitError::NotUtf8`], [`GitError::Unexpected`] or
    /// [`GitError::NotACommit`] when its output cannot be read.
    pub async fn cherry(&self, upstream: &Revision, head: &Revision) -> Result<Cherry, GitError> {
        let operation = GitOperation::Cherry;
        let (upstream, head) = (upstream.to_string(), head.to_string());
        let captured = self
            .run_ok(operation, Reach::Local, &[arg("cherry"), arg(&upstream), arg(&head)])
            .await?;
        parse_cherry(operation, whole(operation, &captured.stdout, self.limits)?)
    }

    /// Refreshes every branch of origin and removes tracking refs for deleted branches.
    ///
    /// # Errors
    /// [`GitError::Run`] and [`GitError::Failed`] when origin cannot be fetched.
    pub async fn refresh_origin_branches(&self) -> Result<(), GitError> {
        self.run_ok(
            GitOperation::Fetch,
            Reach::Network,
            &[
                arg("fetch"),
                arg("--no-tags"),
                arg("--prune"),
                arg(REMOTE),
                arg("+refs/heads/*:refs/remotes/origin/*"),
            ],
        )
        .await
        .map(drop)
    }

    /// Reads the base directly from the remote, independently of local refs.
    ///
    /// # Errors
    /// [`GitError`] when the remote cannot supply the branch's commit.
    pub async fn ls_remote(&self, branch: &BranchName) -> Result<CommitId, GitError> {
        let operation = GitOperation::Fetch;
        let reference = format!("refs/heads/{branch}");
        let captured = self
            .run_ok(
                operation,
                Reach::Network,
                &[
                    arg("ls-remote"),
                    arg("--exit-code"),
                    arg("--refs"),
                    arg(REMOTE),
                    arg(&reference),
                ],
            )
            .await?;
        let output = whole_text(operation, &captured.stdout, self.limits)?;
        let Some((id, found)) = output.trim_end().split_once('\t') else {
            return Err(GitError::Unexpected { operation, output });
        };
        if found != reference {
            return Err(GitError::Unexpected { operation, output });
        }
        id.parse().map_err(|source| GitError::NotACommit { operation, source })
    }

    /// Tells whether `origin` has the branch `branch`.
    ///
    /// The answer comes from the remote itself: a branch that was never pushed has no tracking ref here, but
    /// `origin` may have it.
    ///
    /// # Errors
    /// [`GitError::Run`] and [`GitError::Failed`] when `origin` cannot be asked;
    /// [`GitError::Unexpected`] when git prints something other than the branch.
    pub async fn remote_has_branch(&self, branch: &BranchName) -> Result<bool, GitError> {
        let operation = GitOperation::Fetch;
        let reference = format!("refs/heads/{branch}");
        let captured = self
            .run_ok(
                operation,
                Reach::Network,
                &[arg("ls-remote"), arg("--refs"), arg(REMOTE), arg(&reference)],
            )
            .await?;
        let output = whole_text(operation, &captured.stdout, self.limits)?;
        if output.is_empty() {
            // `origin` has no such branch: git printed nothing.
            return Ok(false);
        }
        for line in output.lines() {
            // A line of `ls-remote` is the commit ID and the ref it names.
            if line.split_once('\t').is_some_and(|(_id, name)| name == reference) {
                return Ok(true);
            }
        }
        Err(GitError::Unexpected { operation, output })
    }

    /// Fetches exactly `commit` from origin without updating a remote-tracking ref.
    ///
    /// # Errors
    /// [`GitError`] when the remote cannot supply the commit.
    pub async fn fetch_commit(&self, commit: &CommitId) -> Result<(), GitError> {
        self.run_ok(
            GitOperation::Fetch,
            Reach::Network,
            &[
                arg("fetch"),
                arg("--no-tags"),
                arg("--no-write-fetch-head"),
                arg("--refmap="),
                arg(REMOTE),
                arg(commit.as_str()),
            ],
        )
        .await
        .map(drop)
    }

    /// Fetches `branch` from `origin` into the reference [`Revision::RemoteBranch`] names; no local branch moves.
    ///
    /// # Errors
    /// [`GitError::Failed`] when there is no `origin`, it has no such branch, or the credentials fail; [`GitError::Run`].
    pub async fn fetch(&self, branch: &BranchName) -> Result<(), GitError> {
        let refspec = format!("+refs/heads/{branch}:refs/remotes/{REMOTE}/{branch}");
        self.run_ok(
            GitOperation::Fetch,
            Reach::Network,
            &[arg("fetch"), arg("--no-tags"), arg(REMOTE), arg(&refspec)],
        )
        .await
        .map(drop)
    }

    /// Moves the worktree to `commit`, with no branch out, and discards the changes in its tracked files.
    ///
    /// # Errors
    /// [`GitError::Failed`] when the repository does not have the commit; [`GitError::Run`].
    pub async fn detach(&self, commit: &CommitId) -> Result<(), GitError> {
        let target = commit.to_string();
        self.run_ok(
            GitOperation::SwitchDetach,
            Reach::Local,
            &[arg("switch"), arg("--detach"), arg("--discard-changes"), arg(&target)],
        )
        .await
        .map(drop)
    }

    /// The blobs in the tree of `commit`, as repository-relative paths.
    ///
    /// # Errors
    /// [`GitError::Run`], [`GitError::Failed`], [`GitError::OutputTooLong`], [`GitError::NotUtf8`] and
    /// [`GitError::Unexpected`].
    pub async fn tree_blobs(&self, commit: &CommitId) -> Result<HashSet<String>, GitError> {
        let operation = GitOperation::LsTree;
        let captured = self
            .run_ok(
                operation,
                Reach::Local,
                &[
                    arg("ls-tree"),
                    arg("-r"),
                    arg("-z"),
                    arg("--full-tree"),
                    arg("--end-of-options"),
                    arg(commit.as_str()),
                ],
            )
            .await?;
        let bytes = whole(operation, &captured.stdout, self.limits)?;
        parse_tree_blobs(operation, bytes)
    }

    /// The command `git` with this handle's identity, signing and environment, and `args`.
    fn command(&self, args: &[&OsStr]) -> Command {
        let mut command = Command::new("git");
        command.current_dir(self.dir.as_path());
        if let WorktreeBinding::Bound(identity) = &self.binding {
            let mut git_dir = OsString::from("--git-dir=");
            git_dir.push(identity.admin.as_path());
            let mut work_tree = OsString::from("--work-tree=");
            work_tree.push(identity.worktree.as_path());
            command
                .arg(git_dir)
                .arg(work_tree)
                .args(["-c", "core.fsmonitor=false", "-c", "diff.external="]);
        }
        match &self.identity.signing_key {
            Some(key) => {
                let mut signing_key = OsString::from("user.signingkey=");
                signing_key.push(key.as_path());
                command
                    .args(["-c", "commit.gpgsign=true", "-c", "gpg.format=ssh", "-c"])
                    .arg(signing_key);
            }
            // The human's own configuration may sign every commit with a key the harness does not have.
            None => {
                command.args(["-c", "commit.gpgsign=false"]);
            }
        }
        command
            .args(args)
            .env("GIT_AUTHOR_NAME", &self.identity.name)
            .env("GIT_AUTHOR_EMAIL", &self.identity.email)
            .env("GIT_COMMITTER_NAME", &self.identity.name)
            .env("GIT_COMMITTER_EMAIL", &self.identity.email)
            // Nobody answers a prompt for credentials; a missing credential must fail, not wait.
            .env("GIT_TERMINAL_PROMPT", "0")
            // Messages that are matched or shown are in one language.
            .env("LC_ALL", "C");
        for (name, value) in self.env.iter() {
            command.env(name.as_str(), value);
        }
        if let WorktreeBinding::Bound(identity) = &self.binding {
            // Pin common configuration and objects; the files refs backend still consults commondir.
            command.env("GIT_COMMON_DIR", identity.common.as_path());
        }
        if self.ambient_config == AmbientConfig::Dropped {
            // Git ignores the numbered keys without the count.
            command
                .env_remove("GIT_CONFIG_COUNT")
                .env_remove("GIT_CONFIG_PARAMETERS");
        }
        command
    }

    /// Runs git with `args` and returns what it did, whether it succeeded or not.
    async fn run(&self, operation: GitOperation, reach: Reach, args: &[&OsStr]) -> Result<Captured, GitError> {
        self.run_feeding(operation, reach, args, Feed::default()).await
    }

    /// [`Git::run`] with what `feed` gives the command. Every call goes through here, so each one is recorded in
    /// `outside_calls`; the input itself is never recorded.
    async fn run_feeding(
        &self,
        operation: GitOperation,
        reach: Reach,
        args: &[&OsStr],
        feed: Feed<'_>,
    ) -> Result<Captured, GitError> {
        let span = git_span(operation);
        let future = async move {
            let (bound_identity, metadata, deferred) = match &self.binding {
                WorktreeBinding::Unbound => (None, None, None),
                WorktreeBinding::Bound(identity) => {
                    let metadata = self.boundary_metadata(identity, None, None).await?;
                    (Some(identity.clone()), Some(metadata), None)
                }
                WorktreeBinding::Deferred(deferred) => {
                    let home = deferred.factory.home().clone();
                    let worktree = deferred.worktree.as_path().to_owned();
                    let loaded = tokio::task::spawn_blocking(move || {
                        let identity = identity::load_record_for_git(&home, &worktree)?;
                        let metadata = identity.command_metadata()?;
                        Ok((identity, metadata))
                    })
                    .await
                    .map_err(|source| trusted::BoundaryError::Inspect {
                        path: self.dir.as_path().to_owned(),
                        source: std::io::Error::other(source),
                    })
                    .and_then(std::convert::identity);
                    match loaded {
                        Ok((identity, metadata)) => (Some(identity), Some(metadata), Some(deferred)),
                        Err(issue) => {
                            deferred.record(&issue);
                            return Err(GitError::Boundary(issue));
                        }
                    }
                }
            };
            let timeout = match reach {
                Reach::Local => self.limits.local_timeout,
                Reach::Network => self.limits.network_timeout,
            };
            let limits = CaptureLimits {
                timeout: self.deadline.map_or(timeout, |deadline| {
                    timeout.min(deadline.saturating_duration_since(tokio::time::Instant::now()))
                }),
                max_bytes: self.limits.max_output_bytes,
            };
            let mut process = match &bound_identity {
                Some(identity) if matches!(self.binding, WorktreeBinding::Deferred(_)) => {
                    let mut effective = Self::for_worktree(identity.clone(), self.identity.clone());
                    effective.env.clone_from(&self.env);
                    effective.limits = self.limits;
                    effective.deadline = self.deadline;
                    effective.ambient_config = self.ambient_config;
                    effective.command(&[])
                }
                _ => self.command(&[]),
            };
            for (name, value) in feed.env {
                process.env(name, value);
            }
            self.configure_network_credentials(reach, &mut process);
            process.args(args);
            let attempt =
                crate::history::calls::Attempt::new(crate::history::calls::Tool::Git, operation.to_string(), &process);
            let started = std::time::Instant::now();
            let mut partial = PartialOutput::default();
            let captured = capture_feeding(process, limits, feed.input, self.deadline, &mut partial).await;
            let duration = started.elapsed();
            if let (Some(identity), Some(before)) = (&bound_identity, metadata)
                && let Err(boundary) = self.boundary_metadata(identity, Some(before), deferred).await
            {
                if let Err(source) = &captured {
                    // Both failures matter; the boundary refusal takes precedence over process failure.
                    tracing::warn!(error = %source, "git process also failed during a metadata refusal");
                }
                return Err(boundary);
            }
            crate::history::calls::record(attempt, duration, &captured, &partial);
            match captured {
                Ok(captured) => {
                    let code = match captured.exit {
                        ExitReport::Exited { code } => Some(code),
                        ExitReport::Signaled { .. } => None,
                    };
                    let outcome = if captured.exit.succeeded() { "ok" } else { "failed" };
                    crate::history::log_outside_call("git", &operation.to_string(), duration, code, outcome);
                    Ok(captured)
                }
                Err(source) => {
                    crate::history::log_outside_call("git", &operation.to_string(), duration, None, "error");
                    Err(GitError::Run { operation, source })
                }
            }
        }
        .instrument(span);
        // Metadata checks add state to every caller; keep that state off their async stacks.
        Box::pin(future).await
    }

    /// Inspects task metadata off the async runtime and logs refusals with its worktree and issue.
    async fn boundary_metadata(
        &self,
        identity: &trusted::WorktreeGitIdentity,
        before: Option<trusted::MetadataSnapshot>,
        deferred: Option<&task::DeferredTaskGit>,
    ) -> Result<trusted::MetadataSnapshot, GitError> {
        let identity = identity.clone();
        let result = tokio::task::spawn_blocking(move || {
            let after = identity.command_metadata()?;
            if let Some(before) = before {
                before.check_unchanged(&after)?;
            }
            Ok(after)
        })
        .await
        .map_err(|source| trusted::BoundaryError::Inspect {
            path: self.dir.as_path().to_owned(),
            source: std::io::Error::other(source),
        })
        .and_then(std::convert::identity);
        match result {
            Ok(metadata) => Ok(metadata),
            Err(issue) => {
                if let Some(deferred) = deferred {
                    deferred.record(&issue);
                } else {
                    tracing::warn!(
                        event = agent_core::log::LogEvent::GitBoundaryRefused.as_str(),
                        task = self.dir.as_path().file_name().and_then(OsStr::to_str),
                        worktree = %self.dir.as_path().display(),
                        issue = %issue,
                        "task git boundary refused: its .git or its git admin directory was changed"
                    );
                }
                Err(GitError::Boundary(issue))
            }
        }
    }

    /// Runs git with `args`; a command that ends with a failure is an error.
    async fn run_ok(&self, operation: GitOperation, reach: Reach, args: &[&OsStr]) -> Result<Captured, GitError> {
        let captured = self.run(operation, reach, args).await?;
        if captured.exit.succeeded() {
            Ok(captured)
        } else {
            Err(failed(operation, &captured))
        }
    }

    /// The tree hash of `commit`.
    ///
    /// # Errors
    /// [`GitError::UnknownRevision`] when `commit` names nothing; [`GitError::Run`], [`GitError::Failed`],
    /// [`GitError::OutputTooLong`], [`GitError::NotUtf8`] and [`GitError::NotACommit`].
    pub async fn tree_hash(&self, commit: &CommitId) -> Result<CommitId, GitError> {
        let operation = GitOperation::TreeHash;
        let spec = format!("{commit}^{{tree}}");
        let captured = self
            .run(
                operation,
                Reach::Local,
                &[
                    arg("rev-parse"),
                    arg("--verify"),
                    arg("--quiet"),
                    arg("--end-of-options"),
                    arg(&spec),
                ],
            )
            .await?;
        match captured.exit {
            ExitReport::Exited { code: 0 } => {}
            ExitReport::Exited { code: 1 } => {
                return Err(GitError::UnknownRevision {
                    revision: commit.to_string(),
                });
            }
            ExitReport::Exited { .. } | ExitReport::Signaled { .. } => return Err(failed(operation, &captured)),
        }
        let printed = whole_text(operation, &captured.stdout, self.limits)?;
        printed
            .trim_end()
            .parse()
            .map_err(|source| GitError::NotACommit { operation, source })
    }

    /// The metadata of `commit` needed to recreate it with [`Git::commit_tree_with_metadata`].
    ///
    /// # Errors
    /// [`GitError::Failed`] also when `commit` names nothing; [`GitError::Run`], [`GitError::OutputTooLong`],
    /// [`GitError::NotUtf8`], [`GitError::Unexpected`] and [`GitError::NotACommit`].
    pub async fn read_commit_metadata(&self, commit: &CommitId) -> Result<CommitMetadata, GitError> {
        let operation = GitOperation::ReadCommitMetadata;
        // Fields separated by NUL bytes: tree, parents, author name, e-mail and date, committer name, e-mail and date,
        // message. The message is last, so that it is kept whole.
        let captured = self
            .run_ok(
                operation,
                Reach::Local,
                &[
                    arg("log"),
                    arg("-1"),
                    arg("--date=raw"),
                    arg("--format=%T%x00%P%x00%an%x00%ae%x00%ad%x00%cn%x00%ce%x00%cd%x00%B"),
                    arg("--end-of-options"),
                    arg(commit.as_str()),
                ],
            )
            .await?;
        let printed = whole_text(operation, &captured.stdout, self.limits)?;
        let fields: Vec<&str> = printed.splitn(9, '\0').collect();
        let [
            tree,
            parents,
            author_name,
            author_email,
            author_time,
            committer_name,
            committer_email,
            committer_time,
            message,
        ] = fields.as_slice()
        else {
            return Err(GitError::Unexpected {
                operation,
                output: printed.clone(),
            });
        };
        let parse = |id: &str| id.parse().map_err(|source| GitError::NotACommit { operation, source });
        Ok(CommitMetadata {
            tree: parse(tree.trim_end())?,
            parents: parents.split_whitespace().map(parse).collect::<Result<_, _>>()?,
            author_name: (*author_name).to_owned(),
            author_email: (*author_email).to_owned(),
            author_time: (*author_time).to_owned(),
            committer_name: (*committer_name).to_owned(),
            committer_email: (*committer_email).to_owned(),
            committer_time: (*committer_time).to_owned(),
            message: message.trim_end().to_owned(),
        })
    }

    /// Creates a commit from `tree` with `parent` as its first parent, with the author, committer, dates and message of
    /// `metadata`, and the other parents of `metadata` after it: a recreated merge keeps the branches it merged. Uses
    /// `git commit-tree`, which writes the commit object and prints its hash.
    ///
    /// The harness's own identity (set by the private command builder) is overridden: the new commit keeps the original
    /// author, committer and dates.
    ///
    /// # Errors
    /// [`GitError::Run`], [`GitError::Failed`], [`GitError::OutputTooLong`], [`GitError::NotUtf8`],
    /// [`GitError::Unexpected`] and [`GitError::NotACommit`].
    pub async fn commit_tree_with_metadata(
        &self,
        tree: &CommitId,
        parent: &CommitId,
        metadata: &CommitMetadata,
    ) -> Result<CommitId, GitError> {
        let operation = GitOperation::CommitTree;
        let mut args = vec![arg("commit-tree"), arg(tree.as_str()), arg("-p"), arg(parent.as_str())];
        for other in metadata.parents.iter().skip(1) {
            args.push(arg("-p"));
            args.push(arg(other.as_str()));
        }
        args.push(arg("-m"));
        args.push(arg(&metadata.message));
        // `@` marks the raw form (seconds and zone), which git reads without guessing.
        let author_date = format!("@{}", metadata.author_time);
        let committer_date = format!("@{}", metadata.committer_time);
        let captured = self
            .run_feeding(
                operation,
                Reach::Local,
                &args,
                Feed {
                    input: None,
                    env: &[
                        ("GIT_AUTHOR_NAME", &metadata.author_name),
                        ("GIT_AUTHOR_EMAIL", &metadata.author_email),
                        ("GIT_AUTHOR_DATE", &author_date),
                        ("GIT_COMMITTER_NAME", &metadata.committer_name),
                        ("GIT_COMMITTER_EMAIL", &metadata.committer_email),
                        ("GIT_COMMITTER_DATE", &committer_date),
                    ],
                },
            )
            .await?;
        if !captured.exit.succeeded() {
            return Err(failed(operation, &captured));
        }
        let printed = whole_text(operation, &captured.stdout, self.limits)?;
        printed
            .trim_end()
            .parse()
            .map_err(|source| GitError::NotACommit { operation, source })
    }
}

/// The callsite for directly constructed `git` operation spans.
static GIT_CALLSITE: tracing::callsite::DefaultCallsite = tracing::callsite::DefaultCallsite::new(&GIT_METADATA);

/// The stable metadata and fields of a `git` operation span.
static GIT_METADATA: tracing::Metadata<'static> = tracing::Metadata::new(
    "git",
    module_path!(),
    tracing::Level::DEBUG,
    Some(file!()),
    Some(line!()),
    Some(module_path!()),
    tracing::field::FieldSet::new(&["operation"], tracing::callsite::Identifier(&GIT_CALLSITE)),
    tracing::metadata::Kind::SPAN,
);

/// Opens a `git` operation span without consulting the process-wide macro-interest cache.
fn git_span(operation: GitOperation) -> tracing::Span {
    crate::history::ensure_scoped_callsites();
    let operation = operation.to_string();
    let operation_text = operation.as_str();
    let fields = GIT_METADATA.fields();
    let field_list = fields.iter().collect::<Vec<_>>();
    let [operation_field] = field_list.as_slice() else {
        // The static metadata and this destructuring must change together.
        return tracing::Span::none();
    };
    let entries = [(operation_field, Some(&operation_text as &dyn tracing::field::Value))];
    tracing::Span::new(&GIT_METADATA, &fields.value_set(&entries))
}

/// Where a command goes, which decides its time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reach {
    /// The local repository only.
    Local,
    /// A remote.
    Network,
}

/// `text` as an argument.
fn arg(text: &str) -> &OsStr {
    OsStr::new(text)
}

/// A few characters of what git (or a file) printed, for an error message: invalid UTF-8 is replaced, because the
/// text is for a human to read.
fn diagnostic(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes)
        .trim()
        .chars()
        .take(MAX_DIAGNOSTIC_CHARS)
        .collect()
}

/// The error for a command that ended with a failure.
fn failed(operation: GitOperation, captured: &Captured) -> GitError {
    let stderr = diagnostic(&captured.stderr.bytes);
    tracing::warn!(
        event = agent_core::log::LogEvent::GitCallFailed.as_str(),
        operation = %operation,
        exit = ?captured.exit,
        stderr = %stderr,
        "a git command failed"
    );
    GitError::Failed {
        operation,
        exit: captured.exit,
        stderr,
    }
}

/// The bytes of `stream`, when it is whole.
fn whole(operation: GitOperation, stream: &Stream, limits: GitLimits) -> Result<&[u8], GitError> {
    if stream.dropped > 0 {
        return Err(GitError::OutputTooLong {
            operation,
            limit: limits.max_output_bytes,
        });
    }
    Ok(&stream.bytes)
}

/// Reads one line of `git rev-list --parents`: the commit, then its parents, all as commit IDs.
fn parse_commit_line(operation: GitOperation, line: &str) -> Result<BranchCommit, GitError> {
    let parse = |id: &str| id.parse().map_err(|source| GitError::NotACommit { operation, source });
    let mut ids = line.split_whitespace();
    let Some(commit) = ids.next() else {
        return Err(GitError::Unexpected {
            operation,
            output: line.to_owned(),
        });
    };
    let parents = ids.map(parse).collect::<Result<Vec<CommitId>, GitError>>()?;
    Ok(BranchCommit {
        commit: parse(commit)?,
        parents,
    })
}

/// What a git command is given beside its arguments.
#[derive(Debug, Default, Clone, Copy)]
struct Feed<'a> {
    /// Its standard input; `None` gives it none.
    input: Option<&'a [u8]>,
    /// Variables set on its environment after the defaults of [`Git::command`], which they override: name and value.
    env: &'a [(&'a str, &'a str)],
}

/// The text of `stream`, when it is whole.
fn whole_text(operation: GitOperation, stream: &Stream, limits: GitLimits) -> Result<String, GitError> {
    let bytes = whole(operation, stream, limits)?;
    String::from_utf8(bytes.to_vec()).map_err(|source| GitError::NotUtf8 { operation, source })
}

/// The text of `stream`.
fn text(operation: GitOperation, stream: &Stream) -> Result<String, GitError> {
    String::from_utf8(stream.bytes.clone()).map_err(|source| GitError::NotUtf8 { operation, source })
}

/// Reads the output of `git status --porcelain=v1 -z`: `XY path` entries, a renamed or copied path followed by the
/// path it came from.
fn parse_status(operation: GitOperation, bytes: &[u8]) -> Result<Vec<StatusEntry>, GitError> {
    let mut entries = Vec::new();
    let mut tokens = bytes.split(|byte| *byte == 0).filter(|token| !token.is_empty());
    while let Some(token) = tokens.next() {
        let unexpected = || GitError::Unexpected {
            operation,
            output: diagnostic(token),
        };
        let Some(&[index, worktree, b' ']) = token.first_chunk::<3>() else {
            return Err(unexpected());
        };
        let path = token.get(3..).filter(|path| !path.is_empty()).ok_or_else(unexpected)?;
        if matches!(index, b'R' | b'C') || matches!(worktree, b'R' | b'C') {
            tokens.next().ok_or_else(unexpected)?;
        }
        entries.push(StatusEntry {
            index: char::from(index),
            worktree: char::from(worktree),
            path: PathBuf::from(OsStr::from_bytes(path)),
        });
    }
    Ok(entries)
}

/// Reads the output of `git ls-tree -r -z`: `<mode> <type> <object>\t<path>\0` entries,
/// collecting the paths whose object type is `blob`.
fn parse_tree_blobs(operation: GitOperation, bytes: &[u8]) -> Result<HashSet<String>, GitError> {
    let mut blobs = HashSet::new();
    for entry in bytes.split(|byte| *byte == 0).filter(|entry| !entry.is_empty()) {
        let unexpected = || GitError::Unexpected {
            operation,
            output: diagnostic(entry),
        };
        let Some(tab_pos) = entry.iter().position(|byte| *byte == b'\t') else {
            return Err(unexpected());
        };
        let (meta, rest) = entry.split_at(tab_pos);
        let path_bytes = rest.get(1..).ok_or_else(unexpected)?;
        if path_bytes.is_empty() {
            return Err(unexpected());
        }
        let mut parts = meta.split(|byte| *byte == b' ');
        let _mode = parts.next().ok_or_else(unexpected)?;
        let obj_type = parts.next().ok_or_else(unexpected)?;
        let _object = parts.next().ok_or_else(unexpected)?;
        if parts.next().is_some() {
            return Err(unexpected());
        }
        if obj_type == b"blob" {
            let path =
                String::from_utf8(path_bytes.to_vec()).map_err(|source| GitError::NotUtf8 { operation, source })?;
            blobs.insert(path);
        }
    }
    Ok(blobs)
}

/// Parses the output of `git cherry`, which consists of lines in the format "+ <commit-id>" or "- <commit-id>"
/// where '+' indicates commits unique to the compared branch and '-' indicates equivalent commits.
///
/// Preserves oldest-first ordering within each category (own vs equivalent).
///
/// # Errors
/// Returns [`GitError::NotUtf8`] for invalid text, [`GitError::Unexpected`] for malformed records,
/// or [`GitError::NotACommit`] for invalid commit identifiers.
fn parse_cherry(operation: GitOperation, bytes: &[u8]) -> Result<Cherry, GitError> {
    let mut own = Vec::new();
    let mut equivalent = Vec::new();

    let output = String::from_utf8(bytes.to_vec()).map_err(|source| GitError::NotUtf8 { operation, source })?;
    for line in output.split_terminator('\n') {
        let (commits, raw) = if let Some(raw) = line.strip_prefix("+ ") {
            (&mut own, raw)
        } else if let Some(raw) = line.strip_prefix("- ") {
            (&mut equivalent, raw)
        } else {
            return Err(GitError::Unexpected {
                operation,
                output: line.to_owned(),
            });
        };
        commits.push(
            raw.parse()
                .map_err(|source| GitError::NotACommit { operation, source })?,
        );
    }

    Ok(Cherry { own, equivalent })
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::process::Command;
    use std::str::FromStr;

    use super::*;

    /// A git that no configuration of the machine reaches.
    fn isolated(dir: &Path, identity: CommitIdentity) -> Git {
        Git::new(abs(dir), identity)
            .with_env(env("GIT_CONFIG_GLOBAL"), "/dev/null")
            .with_env(env("GIT_CONFIG_NOSYSTEM"), "1")
    }

    fn abs(path: &Path) -> AbsolutePath {
        AbsolutePath::from_str(path.to_str().unwrap()).unwrap()
    }

    fn env(name: &str) -> EnvName {
        name.parse().unwrap()
    }

    fn branch(name: &str) -> BranchName {
        name.parse().unwrap()
    }

    fn agent_identity() -> CommitIdentity {
        CommitIdentity::new(
            "codex-1 (team-agents)".to_owned(),
            "codex-1@team-agents.invalid".to_owned(),
            None,
        )
    }

    /// Runs real git for the setup of a test, as someone else than the agent, and returns its trimmed output.
    fn raw(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(["-c", "commit.gpgsign=false", "-c", "protocol.file.allow=always"])
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Fixture Author")
            .env("GIT_AUTHOR_EMAIL", "fixture@example.com")
            .env("GIT_COMMITTER_NAME", "Fixture Author")
            .env("GIT_COMMITTER_EMAIL", "fixture@example.com")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim_end().to_owned()
    }

    /// A repository with one commit on `main`, in a temporary directory.
    struct Fixture {
        /// Keeps the directory alive.
        _tmp: tempfile::TempDir,
        /// The repository.
        repo: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let tmp = tempfile::tempdir().unwrap();
            let repo = tmp.path().canonicalize().unwrap().join("repo");
            std::fs::create_dir(&repo).unwrap();
            raw(&repo, &["init", "-q", "-b", "main"]);
            let fixture = Self { _tmp: tmp, repo };
            fixture.commit("a.txt", "one\n", "First");
            fixture
        }

        /// Commits `content` as `name` in the repository's checkout.
        fn commit(&self, name: &str, content: &str, message: &str) {
            commit_in(&self.repo, name, content, message);
        }

        fn git(&self) -> Git {
            isolated(&self.repo, agent_identity())
        }

        fn head(&self) -> CommitId {
            raw(&self.repo, &["rev-parse", "HEAD"]).parse().unwrap()
        }

        /// A directory beside the repository, for worktrees and remotes.
        fn sibling(&self, name: &str) -> PathBuf {
            self.repo.parent().unwrap().join(name)
        }
    }

    fn commit_in(dir: &Path, name: &str, content: &str, message: &str) {
        std::fs::write(dir.join(name), content).unwrap();
        raw(dir, &["add", name]);
        raw(dir, &["commit", "-q", "-m", message]);
    }

    /// Makes `topic` from `main` with one commit that adds `topic.txt`, and goes back to `main`.
    fn topic_branch(fixture: &Fixture) {
        raw(&fixture.repo, &["checkout", "-q", "-b", "topic"]);
        fixture.commit("topic.txt", "topic\n", "Topic work");
        raw(&fixture.repo, &["checkout", "-q", "main"]);
    }

    // ---- finished reverts and cherry-picks ----------------------------------------------------------------------

    /// Runs git in `dir` with the fixture's identity and returns what it printed, whether it succeeded or not.
    fn git_output(dir: &Path, args: &[&str]) -> std::process::Output {
        Command::new("git")
            .args(["-c", "commit.gpgsign=false", "-c", "protocol.file.allow=always"])
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Fixture Author")
            .env("GIT_AUTHOR_EMAIL", "fixture@example.com")
            .env("GIT_COMMITTER_NAME", "Fixture Author")
            .env("GIT_COMMITTER_EMAIL", "fixture@example.com")
            .output()
            .unwrap()
    }

    /// Runs a git command that must stop with a failure, the way git leaves a revert or cherry-pick at a conflict.
    fn stop_in(dir: &Path, args: &[&str]) {
        let output = git_output(dir, args);
        assert!(
            !output.status.success(),
            "git {args:?} was expected to stop, but it succeeded"
        );
    }

    /// Whether `git switch -c` is refused in `dir`: the symptom of issue #749 while git has an operation under way.
    fn switch_is_refused(dir: &Path) -> bool {
        !git_output(dir, &["switch", "-c", "next-item"]).status.success()
    }

    /// Commits `content` as `a.txt` with the message `Change to <content>`, so that a later change of the same line
    /// conflicts with it.
    fn change_a(fixture: &Fixture, content: &str) {
        fixture.commit("a.txt", content, &format!("Change to {}", content.trim_end()));
    }

    // A revert of two commits stops at a conflict on the first one. The conflict is resolved and committed with
    // `git commit`: git then removes REVERT_HEAD and keeps only the `sequencer` directory, and `git switch` is still
    // refused. `quit` clears that state; the revert commit stays in the log.
    #[tokio::test]
    async fn quit_finished_pick_clears_a_revert_whose_conflict_was_committed() {
        let fixture = Fixture::new();
        change_a(&fixture, "two\n");
        change_a(&fixture, "three\n");
        change_a(&fixture, "four\n");
        stop_in(&fixture.repo, &["revert", "--no-edit", "HEAD~1", "HEAD~2"]);
        std::fs::write(fixture.repo.join("a.txt"), "resolved\n").unwrap();
        raw(&fixture.repo, &["add", "a.txt"]);
        raw(&fixture.repo, &["commit", "-q", "--no-edit"]);
        let git = fixture.git();

        assert!(switch_is_refused(&fixture.repo));
        assert_eq!(
            git.quit_finished_pick().await.unwrap(),
            PickCleared::Quit(PickKind::Revert)
        );
        raw(&fixture.repo, &["switch", "-c", "next-item"]);
        assert!(raw(&fixture.repo, &["log", "--format=%s"]).contains("Revert \"Change to three\""));
    }

    // A cherry-pick of a commit whose change is already on the branch stops with CHERRY_PICK_HEAD and a clean tree,
    // because git will not make an empty commit by itself. That is the cherry-pick state that `quit` clears.
    #[tokio::test]
    async fn quit_finished_pick_clears_a_cherry_pick_that_stopped_at_an_empty_commit() {
        let fixture = Fixture::new();
        topic_branch(&fixture);
        fixture.commit("topic.txt", "topic\n", "Same topic work on main");
        stop_in(&fixture.repo, &["cherry-pick", "topic"]);
        let git = fixture.git();

        assert!(fixture.repo.join(".git/CHERRY_PICK_HEAD").exists());
        assert!(switch_is_refused(&fixture.repo));
        assert_eq!(
            git.quit_finished_pick().await.unwrap(),
            PickCleared::Quit(PickKind::CherryPick)
        );
        assert!(!fixture.repo.join(".git/CHERRY_PICK_HEAD").exists());
        raw(&fixture.repo, &["switch", "-c", "next-item"]);
    }

    // A revert that stopped at a conflict, with a file added on top: the file and the revert state stay.
    #[tokio::test]
    async fn quit_finished_pick_keeps_a_revert_with_uncommitted_changes() {
        let fixture = Fixture::new();
        change_a(&fixture, "two\n");
        change_a(&fixture, "three\n");
        stop_in(&fixture.repo, &["revert", "--no-edit", "HEAD~1"]);
        std::fs::write(fixture.repo.join("notes.txt"), "scratch\n").unwrap();
        let git = fixture.git();

        assert_eq!(
            git.quit_finished_pick().await.unwrap(),
            PickCleared::Kept(PickKind::Revert)
        );
        assert!(fixture.repo.join(".git/REVERT_HEAD").exists());
        assert_eq!(
            std::fs::read_to_string(fixture.repo.join("notes.txt")).unwrap(),
            "scratch\n"
        );
    }

    // The base merge's variant: an untracked file beside a finished cherry-pick does not keep its state (#1151).
    #[tokio::test]
    async fn quit_finished_pick_beside_untracked_clears_a_pick_with_an_untracked_file() {
        let fixture = Fixture::new();
        topic_branch(&fixture);
        fixture.commit("topic.txt", "topic\n", "Same topic work on main");
        stop_in(&fixture.repo, &["cherry-pick", "topic"]);
        std::fs::write(fixture.repo.join("scratch.txt"), "tool output\n").unwrap();
        let git = fixture.git();

        assert_eq!(
            git.quit_finished_pick_beside_untracked().await.unwrap(),
            PickCleared::Quit(PickKind::CherryPick)
        );
        assert!(!fixture.repo.join(".git/CHERRY_PICK_HEAD").exists());
        assert_eq!(
            std::fs::read_to_string(fixture.repo.join("scratch.txt")).unwrap(),
            "tool output\n"
        );
    }

    // A revert that stopped at a conflict has a tracked change: the variant keeps it and its state, like the original.
    #[tokio::test]
    async fn quit_finished_pick_beside_untracked_keeps_a_revert_with_a_tracked_conflict() {
        let fixture = Fixture::new();
        change_a(&fixture, "two\n");
        change_a(&fixture, "three\n");
        stop_in(&fixture.repo, &["revert", "--no-edit", "HEAD~1"]);
        let git = fixture.git();

        assert_eq!(
            git.quit_finished_pick_beside_untracked().await.unwrap(),
            PickCleared::Kept(PickKind::Revert)
        );
        assert!(fixture.repo.join(".git/REVERT_HEAD").exists());
    }

    #[tokio::test]
    async fn quit_finished_pick_does_nothing_in_a_clean_repository() {
        let fixture = Fixture::new();
        let git = fixture.git();

        assert_eq!(git.quit_finished_pick().await.unwrap(), PickCleared::Nothing);
        assert_eq!(raw(&fixture.repo, &["status", "--porcelain"]), "");
    }

    // ---- revisions and branches ---------------------------------------------------------------------------------

    #[tokio::test]
    async fn first_parent_line_includes_first_parent_and_excludes_merged_second_parent() {
        let fixture = Fixture::new();
        let first = fixture.head();
        topic_branch(&fixture);
        let second = raw(&fixture.repo, &["rev-parse", "topic"]).parse().unwrap();
        raw(&fixture.repo, &["merge", "--no-ff", "-m", "Merge topic", "topic"]);
        let merged = fixture.head();
        let git = fixture.git();

        assert_eq!(
            (
                git.on_first_parent_line(&Revision::Head, &first).await.unwrap(),
                git.on_first_parent_line(&Revision::Head, &second).await.unwrap(),
                git.on_first_parent_line(&Revision::Head, &merged).await.unwrap(),
            ),
            (true, false, true)
        );
    }

    #[tokio::test]
    async fn first_parent_line_reports_an_unknown_base() {
        let fixture = Fixture::new();
        let result = fixture
            .git()
            .on_first_parent_line(&Revision::Branch(branch("missing")), &fixture.head())
            .await;

        assert!(matches!(
            result,
            Err(GitError::Failed {
                operation: GitOperation::RevList,
                ..
            })
        ));
    }

    // Rule: HEAD, a branch and a commit name the same commit when they point at it.
    #[tokio::test]
    async fn rev_parse_names_the_commit_of_head_a_branch_and_a_commit() {
        let fixture = Fixture::new();
        let head = fixture.head();

        let by_head = fixture.git().rev_parse(&Revision::Head).await.unwrap();
        let by_branch = fixture
            .git()
            .rev_parse(&Revision::Branch(branch("main")))
            .await
            .unwrap();
        let by_commit = fixture.git().rev_parse(&Revision::Commit(head.clone())).await.unwrap();

        assert_eq!((by_head, by_branch, by_commit), (head.clone(), head.clone(), head));
    }

    // Rule: a revision that names nothing is its own error.
    #[tokio::test]
    async fn rev_parse_of_an_unknown_revision_says_which() {
        let fixture = Fixture::new();

        let result = fixture.git().rev_parse(&Revision::Branch(branch("nothing"))).await;

        assert!(
            matches!(&result, Err(GitError::UnknownRevision { revision }) if revision == "refs/heads/nothing"),
            "{result:?}"
        );
    }

    #[tokio::test]
    async fn resolve_commit_resolves_abbreviated_and_full_commit_ids_and_none_for_unknown() {
        let fixture = Fixture::new();
        let head = fixture.head();
        let short = head.as_str().get(..7).unwrap();

        let git = fixture.git();
        assert_eq!(git.resolve_commit(short).await.unwrap(), Some(head.clone()));
        assert_eq!(git.resolve_commit(head.as_str()).await.unwrap(), Some(head));
        assert_eq!(git.resolve_commit("deadbeef").await.unwrap(), None);
    }

    #[tokio::test]
    async fn tree_blobs_lists_only_blobs_in_commit_tree() {
        let fixture = Fixture::new();
        std::fs::create_dir_all(fixture.repo.join("nested/dir")).unwrap();
        fixture.commit("nested/dir/b.txt", "two\n", "Second");
        let head = fixture.head();

        let blobs = fixture.git().tree_blobs(&head).await.unwrap();
        assert_eq!(
            blobs,
            HashSet::from(["a.txt".to_owned(), "nested/dir/b.txt".to_owned()])
        );
    }

    #[tokio::test]
    async fn tree_blobs_uses_the_requested_commit_and_repository_root() {
        let fixture = Fixture::new();
        let old = fixture.head();
        std::fs::create_dir_all(fixture.repo.join("nested")).unwrap();
        fixture.commit("nested/new.txt", "later\n", "Later file");
        let current = fixture.head();
        let git = isolated(
            &fixture.repo.join("nested"),
            CommitIdentity::new("Fixture".into(), "fixture@example.com".into(), None),
        );

        assert_eq!(git.tree_blobs(&old).await.unwrap(), HashSet::from(["a.txt".to_owned()]));
        assert_eq!(
            git.tree_blobs(&current).await.unwrap(),
            HashSet::from(["a.txt".to_owned(), "nested/new.txt".to_owned()])
        );
    }

    // Rule: a branch is made at a start, found by its tip, and deleted.
    #[tokio::test]
    async fn a_branch_is_created_found_and_deleted() {
        let fixture = Fixture::new();
        let git = fixture.git();
        let topic = branch("agents/codex-1/task");
        assert_eq!(git.branch_tip(&topic).await.unwrap(), None);

        git.branch_create(&topic, &Revision::Head).await.unwrap();
        assert_eq!(git.branch_tip(&topic).await.unwrap(), Some(fixture.head()));

        git.branch_delete(&topic, DeleteMode::Merged).await.unwrap();
        assert_eq!(git.branch_tip(&topic).await.unwrap(), None);
    }

    // Rule: a branch that exists cannot be created again.
    #[tokio::test]
    async fn creating_a_branch_that_exists_fails() {
        let fixture = Fixture::new();

        let result = fixture.git().branch_create(&branch("main"), &Revision::Head).await;

        assert!(
            matches!(
                &result,
                Err(GitError::Failed {
                    operation: GitOperation::BranchCreate,
                    exit: ExitReport::Exited { code: 128 },
                    ..
                })
            ),
            "{result:?}"
        );
    }

    // Rule: a branch with commits of its own needs the force to be deleted.
    #[tokio::test]
    async fn an_unmerged_branch_is_deleted_only_by_force() {
        let fixture = Fixture::new();
        topic_branch(&fixture);
        let git = fixture.git();

        let refused = git.branch_delete(&branch("topic"), DeleteMode::Merged).await;
        assert!(
            matches!(
                &refused,
                Err(GitError::Failed {
                    operation: GitOperation::BranchDelete,
                    ..
                })
            ),
            "{refused:?}"
        );

        git.branch_delete(&branch("topic"), DeleteMode::Force).await.unwrap();
        assert_eq!(git.branch_tip(&branch("topic")).await.unwrap(), None);
    }

    // Rule: a worktree is on the branch git says is out.
    #[tokio::test]
    async fn current_branch_names_the_checked_out_branch() {
        let fixture = Fixture::new();
        raw(&fixture.repo, &["checkout", "-q", "-b", "topic"]);

        let current = fixture.git().current_branch().await.unwrap();

        assert_eq!(current, Some(branch("topic")));
    }

    // Rule: a detached HEAD is the answer "no branch", not a failure.
    #[tokio::test]
    async fn current_branch_is_none_on_detached_head() {
        let fixture = Fixture::new();
        raw(&fixture.repo, &["checkout", "-q", "--detach"]);

        let current = fixture.git().current_branch().await.unwrap();

        assert_eq!(current, None);
    }

    // Rule: a clean worktree is moved to another branch, and HEAD is that branch's tip.
    #[tokio::test]
    async fn switch_branch_moves_a_clean_worktree() {
        let fixture = Fixture::new();
        topic_branch(&fixture);
        let topic_tip = raw(&fixture.repo, &["rev-parse", "topic"]);

        fixture.git().switch_branch(&branch("topic")).await.unwrap();

        assert_eq!(raw(&fixture.repo, &["symbolic-ref", "--short", "HEAD"]), "topic");
        assert_eq!(raw(&fixture.repo, &["rev-parse", "HEAD"]), topic_tip);
    }

    // Rule: changes that the switch would lose stop it, and nothing is changed.
    #[tokio::test]
    async fn switch_branch_refuses_to_lose_changes() {
        let fixture = Fixture::new();
        raw(&fixture.repo, &["checkout", "-q", "-b", "topic"]);
        fixture.commit("a.txt", "topic\n", "Topic changes a.txt");
        raw(&fixture.repo, &["checkout", "-q", "main"]);
        fixture.commit("a.txt", "main\n", "Main changes a.txt");
        std::fs::write(fixture.repo.join("a.txt"), "dirty\n").unwrap();

        let result = fixture.git().switch_branch(&branch("topic")).await;

        assert!(
            matches!(
                &result,
                Err(GitError::Failed {
                    operation: GitOperation::SwitchBranch,
                    ..
                })
            ),
            "{result:?}"
        );
        assert_eq!(raw(&fixture.repo, &["symbolic-ref", "--short", "HEAD"]), "main");
        assert_eq!(std::fs::read_to_string(fixture.repo.join("a.txt")).unwrap(), "dirty\n");
    }

    // ---- worktrees ----------------------------------------------------------------------------------------------

    // Rule: a worktree with a new branch has the files of the start and the branch at it.
    #[tokio::test]
    async fn a_worktree_gets_a_new_branch_at_its_start() {
        let fixture = Fixture::new();
        let path = fixture.sibling("work");
        let task = branch("agents/codex-1/task-1");

        fixture
            .git()
            .worktree_add(
                &abs(&path),
                &WorktreeBranch::New {
                    branch: task.clone(),
                    start: Revision::Branch(branch("main")),
                },
            )
            .await
            .unwrap();

        assert_eq!(std::fs::read_to_string(path.join("a.txt")).unwrap(), "one\n");
        assert_eq!(
            raw(&path, &["rev-parse", "--abbrev-ref", "HEAD"]),
            "agents/codex-1/task-1"
        );
        assert_eq!(fixture.git().branch_tip(&task).await.unwrap(), Some(fixture.head()));
    }

    // Rule: a worktree can take a branch that exists.
    #[tokio::test]
    async fn a_worktree_can_take_an_existing_branch() {
        let fixture = Fixture::new();
        topic_branch(&fixture);
        let path = fixture.sibling("work");

        fixture
            .git()
            .worktree_add(&abs(&path), &WorktreeBranch::Existing(branch("topic")))
            .await
            .unwrap();

        assert!(path.join("topic.txt").is_file());
    }

    // Rule: a branch that is out in another worktree cannot be taken, and the error is git's.
    #[tokio::test]
    async fn a_branch_that_is_out_elsewhere_cannot_be_taken_by_a_worktree() {
        let fixture = Fixture::new();

        let result = fixture
            .git()
            .worktree_add(
                &abs(&fixture.sibling("work")),
                &WorktreeBranch::Existing(branch("main")),
            )
            .await;

        assert!(
            matches!(
                &result,
                Err(GitError::Failed {
                    operation: GitOperation::WorktreeAdd,
                    ..
                })
            ),
            "{result:?}"
        );
    }

    // Rule: a worktree without changes is removed; one with changes only by force.
    #[tokio::test]
    async fn a_worktree_with_changes_is_removed_only_by_force() {
        let fixture = Fixture::new();
        let path = fixture.sibling("work");
        let git = fixture.git();
        git.worktree_add(
            &abs(&path),
            &WorktreeBranch::New {
                branch: branch("task-1"),
                start: Revision::Head,
            },
        )
        .await
        .unwrap();
        std::fs::write(path.join("scratch.txt"), "x").unwrap();

        let refused = git.worktree_remove(&abs(&path), RemoveMode::Clean).await;
        assert!(
            matches!(
                &refused,
                Err(GitError::Failed {
                    operation: GitOperation::WorktreeRemove,
                    ..
                })
            ),
            "{refused:?}"
        );
        assert!(path.exists());

        git.worktree_remove(&abs(&path), RemoveMode::Force).await.unwrap();
        assert!(!path.exists());
    }

    // Rule: a clean worktree is removed.
    #[tokio::test]
    async fn a_clean_worktree_is_removed() {
        let fixture = Fixture::new();
        let path = fixture.sibling("work");
        let git = fixture.git();
        git.worktree_add(
            &abs(&path),
            &WorktreeBranch::New {
                branch: branch("task-1"),
                start: Revision::Head,
            },
        )
        .await
        .unwrap();

        git.worktree_remove(&abs(&path), RemoveMode::Clean).await.unwrap();

        assert!(!path.exists());
    }

    // ---- the state of the tree ----------------------------------------------------------------------------------

    // Rule: a checkout without changes is clean.
    #[tokio::test]
    async fn a_checkout_without_changes_is_clean() {
        let fixture = Fixture::new();

        assert_eq!(fixture.git().tree_state().await.unwrap(), TreeState::Clean);
    }

    // Rule: changed, staged, deleted, renamed and untracked paths are listed, with names git would quote.
    #[tokio::test]
    async fn a_dirty_checkout_lists_its_paths() {
        let fixture = Fixture::new();
        fixture.commit("b.txt", "two\n", "Second");
        fixture.commit("old name.txt", "three\n", "Third");
        std::fs::write(fixture.repo.join("a.txt"), "changed\n").unwrap();
        raw(&fixture.repo, &["mv", "old name.txt", "new żółć.txt"]);
        std::fs::remove_file(fixture.repo.join("b.txt")).unwrap();
        std::fs::write(fixture.repo.join("untracked.txt"), "x").unwrap();

        let state = fixture.git().tree_state().await.unwrap();

        let TreeState::Dirty(mut entries) = state else {
            panic!("the checkout is dirty: {state:?}")
        };
        entries.sort_by(|a, b| a.path.cmp(&b.path));
        let entry = |index, worktree, path: &str| StatusEntry {
            index,
            worktree,
            path: PathBuf::from(path),
        };
        assert_eq!(
            entries,
            vec![
                entry(' ', 'M', "a.txt"),
                entry(' ', 'D', "b.txt"),
                entry('R', ' ', "new żółć.txt"),
                entry('?', '?', "untracked.txt"),
            ]
        );
    }

    // Rule: an answer longer than the bytes that are kept is an error, not a cut list.
    #[tokio::test]
    async fn a_status_longer_than_the_limit_is_an_error() {
        let fixture = Fixture::new();
        std::fs::write(fixture.repo.join("a-file-with-a-rather-long-name.txt"), "x").unwrap();
        let git = fixture.git().with_limits(GitLimits {
            max_output_bytes: 8,
            ..GitLimits::default()
        });

        let result = git.tree_state().await;

        assert!(
            matches!(
                &result,
                Err(GitError::OutputTooLong {
                    operation: GitOperation::Status,
                    limit: 8
                })
            ),
            "{result:?}"
        );
    }

    // ---- merges -------------------------------------------------------------------------------------------------

    // Rule: a merge makes a merge commit with two parents even when a fast-forward is possible; the commit has the
    // agent's identity and the message, and the files of the branch.
    #[tokio::test]
    async fn merge_makes_a_merge_commit_by_the_agent() {
        let fixture = Fixture::new();
        topic_branch(&fixture);
        let before = fixture.head();

        let outcome = fixture
            .git()
            .merge_no_ff(&branch("topic"), "Merge the topic")
            .await
            .unwrap();

        let head = fixture.head();
        assert_eq!(outcome, MergeOutcome::Merged { head: head.clone() });
        assert_eq!(raw(&fixture.repo, &["rev-parse", "HEAD^1"]), before.to_string());
        assert_eq!(
            raw(&fixture.repo, &["rev-parse", "HEAD^2"]),
            raw(&fixture.repo, &["rev-parse", "topic"])
        );
        assert_eq!(
            raw(&fixture.repo, &["log", "-1", "--format=%an <%ae>|%cn <%ce>|%s"]),
            "codex-1 (team-agents) <codex-1@team-agents.invalid>|codex-1 (team-agents) <codex-1@team-agents.invalid>|Merge the topic"
        );
        assert!(fixture.repo.join("topic.txt").is_file());
    }

    // Rule: a branch with nothing new is an answer, not a commit.
    #[tokio::test]
    async fn merging_a_branch_with_nothing_new_changes_nothing() {
        let fixture = Fixture::new();
        raw(&fixture.repo, &["branch", "same"]);
        let before = fixture.head();

        let outcome = fixture.git().merge_no_ff(&branch("same"), "Merge").await.unwrap();

        assert_eq!(outcome, MergeOutcome::AlreadyUpToDate);
        assert_eq!(fixture.head(), before);
    }

    // Rule: a conflict is an answer; the merge waits in the tree until it is aborted, and abort restores the tree.
    #[tokio::test]
    async fn a_conflicting_merge_waits_and_can_be_aborted() {
        let fixture = Fixture::new();
        raw(&fixture.repo, &["checkout", "-q", "-b", "left"]);
        fixture.commit("a.txt", "left\n", "Left");
        raw(&fixture.repo, &["checkout", "-q", "main"]);
        fixture.commit("a.txt", "main\n", "Main");
        let git = fixture.git();
        assert_eq!(git.merge_state().await.unwrap(), MergeState::NotMerging);

        let outcome = git.merge_no_ff(&branch("left"), "Merge left").await.unwrap();

        assert_eq!(outcome, MergeOutcome::Conflicted);
        assert_eq!(git.merge_state().await.unwrap(), MergeState::InProgress);
        assert!(matches!(git.tree_state().await.unwrap(), TreeState::Dirty(_)));

        git.merge_abort().await.unwrap();

        assert_eq!(git.merge_state().await.unwrap(), MergeState::NotMerging);
        assert_eq!(git.tree_state().await.unwrap(), TreeState::Clean);
    }

    // Rule: a second merge while one waits is refused — it must not be taken for a new conflict.
    #[tokio::test]
    async fn a_merge_while_another_waits_is_refused() {
        let fixture = Fixture::new();
        raw(&fixture.repo, &["checkout", "-q", "-b", "left"]);
        fixture.commit("a.txt", "left\n", "Left");
        raw(&fixture.repo, &["checkout", "-q", "main"]);
        fixture.commit("a.txt", "main\n", "Main");
        topic_branch(&fixture);
        let git = fixture.git();
        assert_eq!(
            git.merge_no_ff(&branch("left"), "Merge left").await.unwrap(),
            MergeOutcome::Conflicted
        );

        let result = git.merge_no_ff(&branch("topic"), "Merge topic").await;

        assert!(matches!(&result, Err(GitError::MergeInProgress)), "{result:?}");
        assert_eq!(git.merge_state().await.unwrap(), MergeState::InProgress);
    }

    // Rule: a merge that git refuses for another reason than a conflict is an error with git's words.
    #[tokio::test]
    async fn merging_an_unknown_branch_fails() {
        let fixture = Fixture::new();

        let result = fixture.git().merge_no_ff(&branch("nothing"), "Merge").await;

        assert!(
            matches!(&result, Err(GitError::Failed { operation: GitOperation::Merge, stderr, .. }) if stderr.contains("nothing")),
            "{result:?}"
        );
    }

    // Rule: aborting when no merge is under way is git's error.
    #[tokio::test]
    async fn aborting_without_a_merge_fails() {
        let fixture = Fixture::new();

        let result = fixture.git().merge_abort().await;

        assert!(
            matches!(
                &result,
                Err(GitError::Failed {
                    operation: GitOperation::MergeAbort,
                    ..
                })
            ),
            "{result:?}"
        );
    }

    // Rule: a merge needs a message.
    #[tokio::test]
    async fn a_merge_without_a_message_is_refused() {
        let fixture = Fixture::new();
        topic_branch(&fixture);

        let result = fixture.git().merge_no_ff(&branch("topic"), "  \n").await;

        assert!(matches!(&result, Err(GitError::EmptyMessage)), "{result:?}");
        assert_eq!(raw(&fixture.repo, &["rev-list", "--count", "HEAD"]), "1");
    }

    // ---- identity and signing -----------------------------------------------------------------------------------

    /// A global configuration that signs everything with a key that does not exist, as a human's might.
    fn signing_everything_config(dir: &Path) -> PathBuf {
        let path = dir.join("global.gitconfig");
        std::fs::write(
            &path,
            "[commit]\n\tgpgsign = true\n[gpg]\n\tformat = ssh\n[user]\n\tsigningkey = /nonexistent/key\n",
        )
        .unwrap();
        path
    }

    // Rule: without a signing key the commits are unsigned, even if the human's own git signs everything.
    #[tokio::test]
    async fn without_a_key_the_commit_is_unsigned_whatever_the_global_configuration_says() {
        let fixture = Fixture::new();
        topic_branch(&fixture);
        let config = signing_everything_config(fixture.repo.parent().unwrap());
        let git = fixture
            .git()
            .with_env(env("GIT_CONFIG_GLOBAL"), config.to_str().unwrap());

        let outcome = git.merge_no_ff(&branch("topic"), "Merge").await.unwrap();

        assert!(matches!(outcome, MergeOutcome::Merged { .. }));
        let commit = raw(&fixture.repo, &["cat-file", "commit", "HEAD"]);
        assert!(!commit.contains("gpgsig"), "{commit}");
    }

    // Rule: with a signing key the commit is signed with it.
    #[tokio::test]
    async fn with_a_key_the_commit_is_signed() {
        let fixture = Fixture::new();
        topic_branch(&fixture);
        let key = fixture.sibling("signing-key");
        let generated = Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-C", "test", "-f"])
            .arg(&key)
            .output()
            .unwrap();
        assert!(generated.status.success(), "{generated:?}");
        let identity = CommitIdentity::new("codex-1".to_owned(), "codex-1@example.com".to_owned(), Some(abs(&key)));

        let outcome = isolated(&fixture.repo, identity)
            .merge_no_ff(&branch("topic"), "Merge")
            .await
            .unwrap();

        assert!(matches!(outcome, MergeOutcome::Merged { .. }));
        let commit = raw(&fixture.repo, &["cat-file", "commit", "HEAD"]);
        assert!(commit.contains("gpgsig -----BEGIN SSH SIGNATURE-----"), "{commit}");
    }

    // Rule: the identity of an agent is rendered from the configuration's templates.
    #[test]
    fn the_identity_of_an_agent_comes_from_the_configuration() {
        let config = GitIdentity::default();
        let agent: AgentName = "claude-2".parse().unwrap();

        let identity = CommitIdentity::for_agent(&config, &agent);

        assert_eq!(
            identity,
            CommitIdentity::new(
                "claude-2 (team-agents)".to_owned(),
                "claude-2@team-agents.invalid".to_owned(),
                None
            )
        );
    }

    // ---- push ---------------------------------------------------------------------------------------------------

    /// A bare repository as the `origin` of `fixture`.
    fn with_origin(fixture: &Fixture) -> PathBuf {
        let origin = fixture.sibling("origin.git");
        std::fs::create_dir(&origin).unwrap();
        raw(&origin, &["init", "-q", "--bare", "-b", "main"]);
        raw(&fixture.repo, &["remote", "add", "origin", origin.to_str().unwrap()]);
        origin
    }

    // Rule: a branch is pushed to origin and becomes the branch's upstream.
    #[tokio::test]
    async fn push_sends_the_branch_to_origin_and_sets_its_upstream() {
        let fixture = Fixture::new();
        let origin = with_origin(&fixture);
        topic_branch(&fixture);

        fixture.git().push(&branch("topic")).await.unwrap();

        assert_eq!(
            raw(&origin, &["rev-parse", "refs/heads/topic"]),
            raw(&fixture.repo, &["rev-parse", "topic"])
        );
        assert_eq!(raw(&fixture.repo, &["config", "branch.topic.remote"]), "origin");
    }

    /// Another clone of `origin` that pushes one commit of its own to `branch_name`.
    fn pushed_from_elsewhere(fixture: &Fixture, origin: &Path, branch_name: &str) {
        let other = fixture.sibling("other");
        raw(
            fixture.repo.parent().unwrap(),
            &["clone", "-q", origin.to_str().unwrap(), other.to_str().unwrap()],
        );
        raw(&other, &["checkout", "-q", branch_name]);
        commit_in(&other, "elsewhere.txt", "x", "Elsewhere");
        raw(&other, &["push", "-q", "origin", branch_name]);
    }

    /// Makes the one commit of `topic` again with another message: the same work, another history.
    fn rewrite_topic(fixture: &Fixture) {
        raw(&fixture.repo, &["checkout", "-q", "topic"]);
        raw(
            &fixture.repo,
            &["commit", "-q", "--amend", "-m", "Topic work, told better"],
        );
        raw(&fixture.repo, &["checkout", "-q", "main"]);
    }

    fn refused(result: &Result<(), GitError>, name: &str) -> bool {
        matches!(result, Err(GitError::PushRefused { branch, .. }) if branch.as_str() == name)
    }

    // Rule: a push that is not a fast-forward is refused when origin has commits the harness did not push.
    #[tokio::test]
    async fn a_push_over_commits_of_others_is_refused() {
        let fixture = Fixture::new();
        let origin = with_origin(&fixture);
        let git = fixture.git();
        git.push(&branch("main")).await.unwrap();
        pushed_from_elsewhere(&fixture, &origin, "main");
        let theirs = raw(&origin, &["rev-parse", "refs/heads/main"]);
        fixture.commit("here.txt", "y", "Here");

        let result = git.push(&branch("main")).await;

        assert!(refused(&result, "main"), "{result:?}");
        assert_eq!(raw(&origin, &["rev-parse", "refs/heads/main"]), theirs);
    }

    // Rule: a branch whose history was rewritten since the harness pushed it is written over what the harness pushed.
    #[tokio::test]
    async fn a_rewritten_branch_is_pushed_over_what_the_harness_pushed() {
        let fixture = Fixture::new();
        let origin = with_origin(&fixture);
        topic_branch(&fixture);
        let git = fixture.git();
        git.push(&branch("topic")).await.unwrap();
        rewrite_topic(&fixture);

        git.push(&branch("topic")).await.unwrap();

        assert_eq!(
            raw(&origin, &["rev-parse", "refs/heads/topic"]),
            raw(&fixture.repo, &["rev-parse", "topic"])
        );
        // What was pushed last is what the next rewrite may be pushed over.
        rewrite_topic(&fixture);
        git.push(&branch("topic")).await.unwrap();
        assert_eq!(
            raw(&origin, &["rev-parse", "refs/heads/topic"]),
            raw(&fixture.repo, &["rev-parse", "topic"])
        );
    }

    // Rule: a rewritten branch is not pushed over commits somebody else pushed after the harness.
    #[tokio::test]
    async fn a_rewritten_branch_is_not_pushed_over_commits_of_others() {
        let fixture = Fixture::new();
        let origin = with_origin(&fixture);
        topic_branch(&fixture);
        let git = fixture.git();
        git.push(&branch("topic")).await.unwrap();
        pushed_from_elsewhere(&fixture, &origin, "topic");
        let theirs = raw(&origin, &["rev-parse", "refs/heads/topic"]);
        rewrite_topic(&fixture);

        let result = git.push(&branch("topic")).await;

        assert!(refused(&result, "topic"), "{result:?}");
        assert_eq!(raw(&origin, &["rev-parse", "refs/heads/topic"]), theirs);
    }

    // Rule: a rewritten branch the harness never pushed is not pushed over what origin has, even after a fetch.
    #[tokio::test]
    async fn a_rewritten_branch_the_harness_did_not_push_is_refused() {
        let fixture = Fixture::new();
        let origin = with_origin(&fixture);
        topic_branch(&fixture);
        raw(&fixture.repo, &["push", "-q", "origin", "topic"]);
        let theirs = raw(&origin, &["rev-parse", "refs/heads/topic"]);
        rewrite_topic(&fixture);
        raw(&fixture.repo, &["fetch", "-q", "origin"]);

        let result = fixture.git().push(&branch("topic")).await;

        assert!(refused(&result, "topic"), "{result:?}");
        assert_eq!(raw(&origin, &["rev-parse", "refs/heads/topic"]), theirs);
    }

    // Rule: a tip that origin has already is taken as pushed: a later rewrite is pushed over it.
    #[tokio::test]
    async fn a_tip_origin_has_already_is_adopted_and_a_later_rewrite_is_pushed_over_it() {
        let fixture = Fixture::new();
        let origin = with_origin(&fixture);
        topic_branch(&fixture);
        raw(&fixture.repo, &["push", "-q", "origin", "topic"]);
        let git = fixture.git();
        let tip: CommitId = raw(&fixture.repo, &["rev-parse", "topic"]).parse().unwrap();

        git.adopt_pushed(&branch("topic"), &tip).await.unwrap();
        rewrite_topic(&fixture);
        git.push(&branch("topic")).await.unwrap();

        assert_eq!(
            raw(&origin, &["rev-parse", "refs/heads/topic"]),
            raw(&fixture.repo, &["rev-parse", "topic"])
        );
    }

    // Rule: what the reviewers were asked to look at is kept for a branch, and forgotten with the branch.
    #[tokio::test]
    async fn the_reviewed_tip_of_a_branch_is_kept_and_forgotten_with_the_branch() {
        let fixture = Fixture::new();
        topic_branch(&fixture);
        let git = fixture.git();
        let tip: CommitId = raw(&fixture.repo, &["rev-parse", "topic"]).parse().unwrap();
        assert_eq!(git.reviewed_tip(&branch("topic")).await.unwrap(), None);

        git.record_reviewed(&branch("topic"), &tip).await.unwrap();
        assert_eq!(git.reviewed_tip(&branch("topic")).await.unwrap(), Some(tip));

        git.branch_delete(&branch("topic"), DeleteMode::Force).await.unwrap();
        assert_eq!(git.reviewed_tip(&branch("topic")).await.unwrap(), None);
    }

    // Rule: the commits after a reviewed head are listed oldest first, each with the parents git gives it, so a merge
    // of the base can be told from a commit of the holder.
    #[tokio::test]
    async fn commits_after_lists_each_commit_with_its_parents_oldest_first() {
        let fixture = Fixture::new();
        topic_branch(&fixture);
        fixture.commit("base.txt", "base\n", "Advance main after the topic");
        raw(&fixture.repo, &["checkout", "-q", "topic"]);
        let reviewed = fixture.head();
        fixture.commit("holder.txt", "holder\n", "Holder work");
        let plain = fixture.head();
        raw(&fixture.repo, &["merge", "--no-ff", "-q", "-m", "Merge main", "main"]);
        let merge = fixture.head();
        let main = raw(&fixture.repo, &["rev-parse", "main"]);

        let listed = fixture.git().commits_after(&reviewed, &merge).await.unwrap();

        assert_eq!(
            listed,
            vec![
                BranchCommit {
                    commit: plain.clone(),
                    parents: vec![reviewed.clone()],
                },
                BranchCommit {
                    commit: merge,
                    parents: vec![plain, CommitId::from_str(&main).unwrap()],
                },
            ]
        );
    }

    // Rule: a merge is clean when its tree is the one git makes of its parents; a change of its own makes it unclean.
    #[tokio::test]
    async fn merge_is_clean_tells_a_plain_merge_from_one_with_a_change_of_its_own() {
        let fixture = Fixture::new();
        topic_branch(&fixture);
        fixture.commit("base.txt", "base\n", "Advance main after the topic");
        raw(&fixture.repo, &["checkout", "-q", "topic"]);
        let reviewed = fixture.head();
        raw(&fixture.repo, &["merge", "--no-ff", "-q", "-m", "Merge main", "main"]);
        let plain = fixture
            .git()
            .commits_after(&reviewed, &fixture.head())
            .await
            .unwrap()
            .remove(0);
        raw(&fixture.repo, &["reset", "-q", "--hard", reviewed.as_str()]);
        raw(&fixture.repo, &["merge", "--no-ff", "--no-commit", "-q", "main"]);
        std::fs::write(fixture.repo.join("extra.txt"), "a change the merge does not make\n").unwrap();
        raw(&fixture.repo, &["add", "extra.txt"]);
        raw(&fixture.repo, &["commit", "-q", "-m", "Merge main with a change"]);
        let edited = fixture
            .git()
            .commits_after(&reviewed, &fixture.head())
            .await
            .unwrap()
            .remove(0);

        assert!(fixture.git().merge_is_clean(&plain).await.unwrap());
        assert!(!fixture.git().merge_is_clean(&edited).await.unwrap());
    }

    // Rule: a commit that is not a merge is not a clean merge.
    #[tokio::test]
    async fn merge_is_clean_is_false_for_a_commit_with_one_parent() {
        let fixture = Fixture::new();
        let first = fixture.head();
        fixture.commit("holder.txt", "holder\n", "Holder work");
        let listed = fixture
            .git()
            .commits_after(&first, &fixture.head())
            .await
            .unwrap()
            .remove(0);

        assert!(!fixture.git().merge_is_clean(&listed).await.unwrap());
    }

    // Rule: nothing after the reviewed head is an empty answer, not a failure.
    #[tokio::test]
    async fn commits_after_the_reviewed_head_itself_is_empty() {
        let fixture = Fixture::new();
        let head = fixture.head();

        assert_eq!(fixture.git().commits_after(&head, &head).await.unwrap(), Vec::new());
    }

    // Rule: a deleted branch leaves nothing a later branch of the same name could be pushed over.
    #[tokio::test]
    async fn deleting_a_branch_forgets_what_was_pushed_of_it() {
        let fixture = Fixture::new();
        let origin = with_origin(&fixture);
        topic_branch(&fixture);
        let git = fixture.git();
        git.push(&branch("topic")).await.unwrap();
        let pushed = raw(&origin, &["rev-parse", "refs/heads/topic"]);

        git.branch_delete(&branch("topic"), DeleteMode::Force).await.unwrap();
        raw(&fixture.repo, &["checkout", "-q", "--orphan", "topic"]);
        fixture.commit("again.txt", "again\n", "Another beginning");
        raw(&fixture.repo, &["checkout", "-q", "main"]);
        let result = git.push(&branch("topic")).await;

        assert!(refused(&result, "topic"), "{result:?}");
        assert_eq!(raw(&origin, &["rev-parse", "refs/heads/topic"]), pushed);
    }

    // Rule: a repository without origin cannot be pushed to.
    #[tokio::test]
    async fn pushing_without_an_origin_fails() {
        let fixture = Fixture::new();

        let result = fixture.git().push(&branch("main")).await;

        assert!(
            matches!(
                &result,
                Err(GitError::Failed {
                    operation: GitOperation::Push,
                    ..
                })
            ),
            "{result:?}"
        );
    }

    // ---- the branches of origin ---------------------------------------------------------------------------------

    // Rule (#868): a branch that origin has is told apart from one that origin has not.
    #[tokio::test]
    async fn remote_has_branch_is_true_for_a_branch_that_origin_has() {
        let fixture = Fixture::new();
        with_origin(&fixture);
        topic_branch(&fixture);
        raw(&fixture.repo, &["push", "-q", "origin", "main"]);
        raw(&fixture.repo, &["push", "-q", "origin", "topic"]);

        let has = fixture.git().remote_has_branch(&branch("topic")).await.unwrap();

        assert!(has, "origin has the branch topic");
    }

    // Rule (#868): a branch that origin has not is told apart from one that origin has.
    #[tokio::test]
    async fn remote_has_branch_is_false_for_a_branch_that_origin_has_not() {
        let fixture = Fixture::new();
        with_origin(&fixture);
        topic_branch(&fixture);
        raw(&fixture.repo, &["push", "-q", "origin", "main"]);

        let has = fixture.git().remote_has_branch(&branch("topic")).await.unwrap();

        assert!(!has, "origin has no branch topic");
    }

    // Rule (#868): a repository without origin cannot be asked about its branches.
    #[tokio::test]
    async fn remote_has_branch_fails_when_there_is_no_origin() {
        let fixture = Fixture::new();

        let error = fixture.git().remote_has_branch(&branch("main")).await.unwrap_err();

        assert!(
            matches!(
                error,
                GitError::Failed {
                    operation: GitOperation::Fetch,
                    ..
                }
            ),
            "{error:?}"
        );
    }

    // ---- running ------------------------------------------------------------------------------------------------

    // Rule: a command that runs over its time is killed and reported, also when a hook hangs.
    #[tokio::test]
    async fn a_command_over_its_time_is_an_error() {
        let fixture = Fixture::new();
        topic_branch(&fixture);
        let hook = fixture.repo.join(".git/hooks/pre-merge-commit");
        std::fs::write(&hook, "#!/bin/sh\nsleep 300\n").unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        let git = fixture.git().with_limits(GitLimits {
            local_timeout: Duration::from_millis(500),
            ..GitLimits::default()
        });

        let result = git.merge_no_ff(&branch("topic"), "Merge").await;

        assert!(
            matches!(
                &result,
                Err(GitError::Run {
                    operation: GitOperation::Merge,
                    source: CaptureError::Timeout { .. }
                })
            ),
            "{result:?}"
        );
    }

    // Rule: a checkout that does not exist is a failure to run git, not a git answer.
    #[tokio::test]
    async fn a_missing_checkout_is_a_run_error() {
        let tmp = tempfile::tempdir().unwrap();
        let git = isolated(&tmp.path().join("missing"), agent_identity());

        let result = git.rev_parse(&Revision::Head).await;

        assert!(
            matches!(
                &result,
                Err(GitError::Run {
                    operation: GitOperation::RevParse,
                    source: CaptureError::Spawn { .. }
                })
            ),
            "{result:?}"
        );
    }

    // ---- answers real git does not give -------------------------------------------------------------------------

    /// A git in a temporary directory whose `git` is a script that runs `body`: for the answers a real git never
    /// gives, which the code must still refuse with a typed error.
    fn scripted_git(body: &str) -> (tempfile::TempDir, Git) {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        let script = bin.join("git");
        std::fs::write(&script, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let git = Git::new(abs(dir.path()), agent_identity()).with_env(env("PATH"), bin.to_str().unwrap());
        (dir, git)
    }

    // Whitespace-only output is not the empty result from `ls-remote`.
    #[tokio::test]
    async fn remote_has_branch_rejects_whitespace_only_output() {
        let (_dir, git) = scripted_git("printf ' \\t\\n'");

        let result = git.remote_has_branch(&branch("topic")).await;

        assert!(
            matches!(
                &result,
                Err(GitError::Unexpected {
                    operation: GitOperation::Fetch,
                    output
                }) if output == " \t\n"
            ),
            "{result:?}"
        );
    }

    // Rule: what git prints for a revision must be a commit ID.
    #[tokio::test]
    async fn a_revision_that_prints_no_commit_id_is_an_error() {
        let (_dir, git) = scripted_git("printf 'not-a-commit\\n'");

        let result = git.rev_parse(&Revision::Head).await;

        assert!(
            matches!(
                &result,
                Err(GitError::NotACommit {
                    operation: GitOperation::RevParse,
                    ..
                })
            ),
            "{result:?}"
        );
    }

    // Rule: output that is not text is refused, not decoded by guessing.
    #[tokio::test]
    async fn output_that_is_not_utf8_is_an_error() {
        let (_dir, git) = scripted_git("printf '\\377\\376\\n'");

        let result = git.rev_parse(&Revision::Head).await;

        assert!(
            matches!(
                &result,
                Err(GitError::NotUtf8 {
                    operation: GitOperation::RevParse,
                    ..
                })
            ),
            "{result:?}"
        );
    }

    // Rule: a status that is not the porcelain format is refused.
    #[tokio::test]
    async fn a_status_in_another_format_is_an_error() {
        let (_dir, git) = scripted_git("printf 'x\\0'");

        let result = git.tree_state().await;

        assert!(
            matches!(&result, Err(GitError::Unexpected { operation: GitOperation::Status, output }) if output == "x"),
            "{result:?}"
        );
    }

    // Rule: a rename that lacks the path it came from is refused.
    #[tokio::test]
    async fn a_rename_without_its_origin_is_an_error() {
        let (_dir, git) = scripted_git("printf 'R  new.txt\\0'");

        let result = git.tree_state().await;

        assert!(
            matches!(
                &result,
                Err(GitError::Unexpected {
                    operation: GitOperation::Status,
                    ..
                })
            ),
            "{result:?}"
        );
    }

    #[tokio::test]
    async fn commit_lookup_propagates_git_failure_instead_of_reporting_missing() {
        let (_dir, git) = scripted_git("exit 128");
        let result = git.resolve_commit("abcdef0").await;
        assert!(matches!(
            result,
            Err(GitError::Failed {
                operation: GitOperation::RevParse,
                ..
            })
        ));
    }

    #[tokio::test]
    async fn commit_lookup_rejects_invalid_commit_output() {
        let (_dir, git) = scripted_git("printf 'not-a-commit\\n'");
        let result = git.resolve_commit("abcdef0").await;
        assert!(matches!(
            result,
            Err(GitError::NotACommit {
                operation: GitOperation::RevParse,
                ..
            })
        ));
    }

    #[tokio::test]
    async fn commit_lookup_propagates_a_missing_worktree() {
        let tmp = tempfile::tempdir().unwrap();
        let git = isolated(&tmp.path().join("missing"), agent_identity());
        let result = git.resolve_commit("abcdef0").await;
        assert!(matches!(
            result,
            Err(GitError::Run {
                operation: GitOperation::RevParse,
                source: CaptureError::Spawn { .. }
            })
        ));
    }
    #[tokio::test]
    async fn origin_contains_head_only_when_a_remote_branch_contains_every_commit() {
        let fixture = Fixture::new();
        let git = fixture.git();
        assert!(!git.head_on_origin().await.unwrap());
        raw(&fixture.repo, &["update-ref", "refs/remotes/other/main", "HEAD"]);
        assert!(!git.head_on_origin().await.unwrap());
        raw(&fixture.repo, &["update-ref", "refs/remotes/origin/topic", "HEAD"]);
        assert!(git.head_on_origin().await.unwrap());
        fixture.commit("λ.txt", "local work", "Unpushed");
        assert!(!git.head_on_origin().await.unwrap());
        raw(&fixture.repo, &["update-ref", "refs/remotes/origin/topic", "HEAD"]);
        assert!(git.head_on_origin().await.unwrap());
        raw(&fixture.repo, &["reset", "--hard", "HEAD~1"]);
        assert!(git.head_on_origin().await.unwrap());
    }

    #[tokio::test]
    async fn origin_contains_head_propagates_git_failure() {
        let (_dir, git) = scripted_git("exit 7");
        let error = git.head_on_origin().await.unwrap_err();
        assert!(matches!(
            error,
            GitError::Failed {
                operation: GitOperation::RemoteContains,
                ..
            }
        ));
    }
    #[tokio::test]
    async fn refreshing_origin_branches_discovers_published_history_and_prunes_deleted_branches() {
        let fixture = Fixture::new();
        let origin = fixture.sibling("origin.git");
        std::fs::create_dir(&origin).unwrap();
        raw(&origin, &["init", "-q", "--bare"]);
        raw(&fixture.repo, &["remote", "add", "origin", origin.to_str().unwrap()]);
        raw(&fixture.repo, &["push", "-q", "origin", "HEAD:topic"]);
        raw(&fixture.repo, &["update-ref", "-d", "refs/remotes/origin/topic"]);
        let git = fixture.git();
        git.refresh_origin_branches().await.unwrap();
        assert!(git.head_on_origin().await.unwrap());
        raw(&origin, &["update-ref", "-d", "refs/heads/topic"]);
        git.refresh_origin_branches().await.unwrap();
        assert!(!git.head_on_origin().await.unwrap());
    }

    #[tokio::test]
    async fn refreshing_origin_branches_propagates_fetch_failure() {
        let (_dir, git) = scripted_git("exit 7");
        let error = git.refresh_origin_branches().await.unwrap_err();
        assert!(matches!(
            error,
            GitError::Failed {
                operation: GitOperation::Fetch,
                ..
            }
        ));
    }
    #[tokio::test]
    async fn pr_size_counts_changes_outside_tests_at_the_named_head() {
        let fixture = Fixture::new();
        let base = fixture.head();
        fixture.commit(
            "lib.rs",
            "//! Production.\npub fn value() {}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn example() {}\n}\n",
            "Add production and inline tests",
        );
        fixture.commit("tests.rs", "test only\n", "Add tests");
        fixture.commit("Cargo.lock", "generated\n", "Regenerate lock");
        fixture.commit("sample.snap", "snapshot\n", "Record snapshot");
        fixture.commit("README.md", "Żółć.\n", "Document");
        let head = fixture.head();
        fixture.commit("later.txt", "unrelated\n", "Move checkout beyond measured head");
        let count = fixture
            .git()
            .pull_request_size(&Revision::Commit(base.clone()), &head)
            .await
            .unwrap();
        assert_eq!(count, 4);
        assert_eq!(
            fixture
                .git()
                .pull_request_size(&Revision::Commit(base), &fixture.head())
                .await
                .unwrap(),
            5
        );
    }
    #[tokio::test]
    async fn base_preflight_fetches_and_reports_the_count_and_first_unpushed_commit() {
        let fixture = Fixture::new();
        with_origin(&fixture);
        raw(&fixture.repo, &["push", "-q", "origin", "main"]);
        fixture.commit("one", "one", "Żółć first unpublished");
        let first = fixture.head();
        fixture.commit("two", "two", "Second unpublished");
        let expected = agent_core::state::UnpushedBase {
            branch: branch("main"),
            count: std::num::NonZeroU64::new(2).unwrap(),
            first,
            subject: "Żółć first unpublished".to_owned(),
        };
        assert_eq!(
            fixture.git().unpushed_base(&branch("main")).await.unwrap(),
            Some(expected)
        );
    }

    #[tokio::test]
    async fn base_preflight_preserves_equal_behind_and_no_origin_branches() {
        let fixture = Fixture::new();
        let git = fixture.git();
        assert_eq!(git.unpushed_base(&branch("main")).await.unwrap(), None);
        let origin = with_origin(&fixture);
        raw(&fixture.repo, &["push", "-q", "origin", "main"]);
        assert_eq!(git.unpushed_base(&branch("main")).await.unwrap(), None);
        let local = fixture.head();
        pushed_from_elsewhere(&fixture, &origin, "main");
        assert_eq!(git.unpushed_base(&branch("main")).await.unwrap(), None);
        assert_eq!(git.branch_tip(&branch("main")).await.unwrap(), Some(local));
        let remote = raw(&origin, &["rev-parse", "main"]);
        assert_eq!(
            git.rev_parse(&Revision::RemoteBranch(branch("main")))
                .await
                .unwrap()
                .as_str(),
            remote
        );
        fixture.commit("local", "local", "Diverged local");
        assert_eq!(
            git.unpushed_base(&branch("main")).await.unwrap().unwrap().count.get(),
            1
        );
    }

    #[tokio::test]
    async fn base_preflight_refuses_a_failed_fetch_even_with_a_stale_remote_ref() {
        let fixture = Fixture::new();
        with_origin(&fixture);
        raw(&fixture.repo, &["push", "-q", "origin", "main"]);
        raw(
            &fixture.repo,
            &["remote", "set-url", "origin", "/nonexistent/example.git"],
        );
        let result = fixture.git().unpushed_base(&branch("main")).await;
        assert!(
            matches!(
                result,
                Err(GitError::Failed {
                    operation: GitOperation::Fetch,
                    ..
                })
            ),
            "{result:?}"
        );
    }

    #[tokio::test]
    async fn base_preflight_reads_a_signed_unpublished_commit_while_git_shows_signatures() {
        let fixture = Fixture::new();
        with_origin(&fixture);
        raw(&fixture.repo, &["push", "-q", "origin", "main"]);
        let key = fixture.sibling("signing_key");
        let generated = Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", ""])
            .arg("-f")
            .arg(&key)
            .status()
            .unwrap();
        assert!(generated.success());
        raw(&fixture.repo, &["config", "gpg.format", "ssh"]);
        raw(&fixture.repo, &["config", "user.signingkey", key.to_str().unwrap()]);
        raw(&fixture.repo, &["config", "log.showSignature", "true"]);
        std::fs::write(fixture.repo.join("signed.txt"), "signed\n").unwrap();
        raw(&fixture.repo, &["add", "signed.txt"]);
        raw(&fixture.repo, &["commit", "-q", "-S", "-m", "Signed unpublished"]);
        let expected = agent_core::state::UnpushedBase {
            branch: branch("main"),
            count: std::num::NonZeroU64::new(1).unwrap(),
            first: fixture.head(),
            subject: "Signed unpublished".to_owned(),
        };

        let found = fixture.git().unpushed_base(&branch("main")).await;

        assert_eq!(found.unwrap(), Some(expected));
    }

    #[tokio::test]
    async fn cherry_carried_identifies_equivalent_only_commits() {
        let cherry = Cherry {
            own: vec![],
            equivalent: vec!["abcdef1234567890abcdef1234567890abcdef12".parse().unwrap()],
        };
        assert!(cherry.carried());

        let cherry = Cherry {
            own: vec!["abcdef1234567890abcdef1234567890abcdef12".parse().unwrap()],
            equivalent: vec![],
        };
        assert!(!cherry.carried());

        let cherry = Cherry {
            own: vec![],
            equivalent: vec![],
        };
        assert!(!cherry.carried());
    }

    #[tokio::test]
    async fn parse_cherry_handles_valid_input() {
        let input = b"+ abcdef1234567890abcdef1234567890abcdef12\n- fedcba9876543210fedcba9876543210fedcba98\n";
        let cherry = parse_cherry(GitOperation::Log, input).unwrap();
        assert_eq!(cherry.own.len(), 1);
        assert_eq!(cherry.equivalent.len(), 1);
        assert_eq!(cherry.own[0].as_str(), "abcdef1234567890abcdef1234567890abcdef12");
        assert_eq!(
            cherry.equivalent[0].as_str(),
            "fedcba9876543210fedcba9876543210fedcba98"
        );
    }

    #[tokio::test]
    async fn parse_cherry_rejects_invalid_commit_ids() {
        let input = b"+ not-a-commit-id\n";
        let result = parse_cherry(GitOperation::Log, input);
        assert!(matches!(result, Err(GitError::NotACommit { .. })));
    }

    #[tokio::test]
    async fn parse_cherry_rejects_malformed_lines() {
        let input = b"invalid line\n";
        let result = parse_cherry(GitOperation::Log, input);
        assert!(matches!(result, Err(GitError::Unexpected { .. })));
    }

    #[tokio::test]
    async fn parse_cherry_preserves_ordering() {
        // Using valid commit IDs with the correct length (40 characters)
        let input = b"+ abcdef1234567890abcdef1234567890abcdef12\n+ fedcba9876543210fedcba9876543210fedcba98\n- 1234567890abcdef1234567890abcdef12345678\n- 8765432109fedcba8765432109fedcba87654321\n";
        let cherry = parse_cherry(GitOperation::Log, input).unwrap();
        assert_eq!(cherry.own.len(), 2);
        assert_eq!(cherry.equivalent.len(), 2);
        // Should preserve the order from the input
        assert_eq!(cherry.own[0].as_str(), "abcdef1234567890abcdef1234567890abcdef12");
        assert_eq!(cherry.own[1].as_str(), "fedcba9876543210fedcba9876543210fedcba98");
        assert_eq!(
            cherry.equivalent[0].as_str(),
            "1234567890abcdef1234567890abcdef12345678"
        );
        assert_eq!(
            cherry.equivalent[1].as_str(),
            "8765432109fedcba8765432109fedcba87654321"
        );
    }

    #[tokio::test]
    async fn cherry_classifies_equivalent_mixed_and_ancestor_histories() {
        for picked in 0..=2 {
            let fixture = Fixture::new();
            let ancestor = fixture.head();
            raw(&fixture.repo, &["switch", "-q", "-c", "topic"]);
            fixture.commit("topic-one.txt", "one\n", "First topic patch");
            let first = fixture.head();
            fixture.commit("topic-two.txt", "two\n", "Second topic patch");
            let second = fixture.head();
            raw(&fixture.repo, &["switch", "-q", "main"]);
            fixture.commit("main.txt", "base\n", "Move main before carrying patches");
            let commits = [first, second];
            for id in commits.iter().take(picked) {
                raw(&fixture.repo, &["cherry-pick", id.as_str()]);
            }
            let found = fixture
                .git()
                .cherry(&Revision::Branch(branch("main")), &Revision::Branch(branch("topic")))
                .await
                .unwrap();
            assert_eq!(
                found,
                Cherry {
                    own: commits.iter().skip(picked).cloned().collect(),
                    equivalent: commits.iter().take(picked).cloned().collect(),
                }
            );
            assert_eq!(found.carried(), picked == 2);
            let ancestor = fixture
                .git()
                .cherry(&Revision::Branch(branch("main")), &Revision::Commit(ancestor))
                .await
                .unwrap();
            assert_eq!(
                ancestor,
                Cherry {
                    own: Vec::new(),
                    equivalent: Vec::new()
                }
            );
            assert!(!ancestor.carried());
        }
    }

    #[tokio::test]
    async fn cherry_reports_a_missing_revision_as_a_failed_comparison() {
        let fixture = Fixture::new();
        let found = fixture
            .git()
            .cherry(&Revision::Branch(branch("main")), &Revision::Branch(branch("missing")))
            .await;
        assert!(matches!(
            found,
            Err(GitError::Failed {
                operation: GitOperation::Cherry,
                ..
            })
        ));
    }

    // Rule: a cut comparison is an error: the lines after the cut could name commits of the branch's own.
    #[tokio::test]
    async fn a_cherry_longer_than_the_limit_is_an_error_not_a_carried_branch() {
        let fixture = Fixture::new();
        raw(&fixture.repo, &["switch", "-q", "-c", "topic"]);
        fixture.commit("topic-one.txt", "one\n", "Carried topic patch");
        let carried = fixture.head();
        fixture.commit("topic-two.txt", "two\n", "Own topic patch");
        raw(&fixture.repo, &["switch", "-q", "main"]);
        fixture.commit("main.txt", "base\n", "Move main before carrying the patch");
        raw(&fixture.repo, &["cherry-pick", carried.as_str()]);
        // One line of `git cherry` is a sign, a space, 40 hexadecimal digits and a newline: the own commit is cut off.
        let git = fixture.git().with_limits(GitLimits {
            max_output_bytes: 43,
            ..GitLimits::default()
        });

        let result = git
            .cherry(&Revision::Branch(branch("main")), &Revision::Branch(branch("topic")))
            .await;

        assert!(
            matches!(
                &result,
                Err(GitError::OutputTooLong {
                    operation: GitOperation::Cherry,
                    limit: 43
                })
            ),
            "{result:?}"
        );
    }

    #[test]
    fn parse_cherry_keeps_the_utf8_error_and_rejects_empty_records() {
        assert!(matches!(
            parse_cherry(GitOperation::Cherry, b"+ \xff\n"),
            Err(GitError::NotUtf8 {
                operation: GitOperation::Cherry,
                ..
            })
        ));
        assert!(matches!(
            parse_cherry(GitOperation::Cherry, b"\n"),
            Err(GitError::Unexpected {
                operation: GitOperation::Cherry,
                ..
            })
        ));
    }

    // ---- tree_hash, read_commit_metadata, commit_tree_with_metadata ---------------------------------------

    #[tokio::test]
    async fn tree_hash_returns_the_tree_of_a_commit() {
        let fixture = Fixture::new();
        let git = fixture.git();
        let head = fixture.head();

        let tree = git.tree_hash(&head).await.unwrap();
        assert_ne!(tree, head, "the tree hash must differ from the commit id itself");
    }

    #[tokio::test]
    async fn tree_hash_returns_unknown_revision_for_bogus_commit() {
        let fixture = Fixture::new();
        let git = fixture.git();
        let bogus: CommitId = "deadbeefdeadbeefdeadbeefdeadbeefdeadbeef".parse().unwrap();

        let result = git.tree_hash(&bogus).await;
        assert!(
            matches!(&result, Err(GitError::UnknownRevision { revision }) if *revision == bogus.to_string()),
            "{result:?}"
        );
    }

    #[tokio::test]
    async fn read_commit_metadata_reads_author_and_committer() {
        let fixture = Fixture::new();
        let git = fixture.git();
        let head = fixture.head();

        let meta = git.read_commit_metadata(&head).await.unwrap();
        // RED: stub returns empty metadata — the real commit has an author and a message.
        assert!(!meta.author_name.is_empty(), "RED: stub returns empty author");
        assert_eq!(meta.message, "First", "RED: stub returns empty message");
        assert!(meta.tree != head, "tree should differ from the commit itself");
    }

    #[tokio::test]
    async fn commit_tree_with_metadata_creates_a_new_commit_and_preserves_metadata() {
        let fixture = Fixture::new();
        let git = fixture.git();
        let head = fixture.head();
        let meta = git.read_commit_metadata(&head).await.unwrap();

        // Recreate the commit with a different message on top of the same head.
        let new_meta = CommitMetadata {
            message: "Recreated with commit-tree".to_owned(),
            ..meta.clone()
        };
        let new_commit = git
            .commit_tree_with_metadata(&meta.tree, &head, &new_meta)
            .await
            .unwrap();

        // The new commit must be different from the parent.
        assert_ne!(new_commit, head, "commit_tree must create a new commit");

        // The new commit should have the expected tree and message.
        let new_meta = git.read_commit_metadata(&new_commit).await.unwrap();
        assert_eq!(new_meta.tree, meta.tree, "tree should be the same");
        assert_eq!(new_meta.message, "Recreated with commit-tree");
        // Author and committer should be preserved from the original.
        assert_eq!(new_meta.author_name, meta.author_name);
        assert_eq!(new_meta.author_email, meta.author_email);
        assert_eq!(new_meta.committer_name, meta.committer_name);
        assert_eq!(new_meta.committer_email, meta.committer_email);
    }

    #[tokio::test]
    async fn commit_tree_with_metadata_preserves_dates() {
        let fixture = Fixture::new();
        let git = fixture.git();
        let head = fixture.head();
        let meta = git.read_commit_metadata(&head).await.unwrap();

        let recreated = git.commit_tree_with_metadata(&meta.tree, &head, &meta).await.unwrap();
        // The recreated commit must be different from the original.
        assert_ne!(recreated, head, "recreated commit must differ from original");

        let recreated_meta = git.read_commit_metadata(&recreated).await.unwrap();
        assert_eq!(recreated_meta.author_time, meta.author_time, "author date preserved");
        assert_eq!(
            recreated_meta.committer_time, meta.committer_time,
            "committer date preserved"
        );
        assert!(!recreated_meta.author_time.is_empty(), "author time must not be empty");
    }

    // ---- branch_move_if_tree_clean --------------------------------------------------------------------------------

    #[tokio::test]
    async fn branch_move_if_tree_clean_moves_a_branch_when_the_worktree_is_clean() {
        let fixture = Fixture::new();
        let git = fixture.git();
        let first = fixture.head();
        // Make a second commit so we have something to move to.
        fixture.commit("second.txt", "second\n", "Second commit");
        let second = fixture.head();
        let branch = branch("test-move");

        // Create the branch at the first commit.
        git.branch_point(&branch, &first).await.unwrap();
        assert_eq!(git.branch_tip(&branch).await.unwrap(), Some(first.clone()));

        // Move it to the second commit; the worktree is clean.
        git.branch_move_if_tree_clean(&branch, &second).await.unwrap();
        assert_eq!(git.branch_tip(&branch).await.unwrap(), Some(second));
    }

    #[tokio::test]
    async fn branch_move_if_tree_clean_refuses_when_the_worktree_is_dirty() {
        let fixture = Fixture::new();
        let git = fixture.git();
        let first = fixture.head();
        fixture.commit("second.txt", "second\n", "Second commit");
        let second = fixture.head();
        let branch = branch("test-move");

        git.branch_point(&branch, &first).await.unwrap();
        // Dirty the worktree with an unstaged change.
        std::fs::write(fixture.repo.join("unstaged.txt"), "dirty\n").unwrap();

        let result = git.branch_move_if_tree_clean(&branch, &second).await;
        assert!(matches!(result, Err(GitError::WorkTreeDirty)), "{result:?}");
        // The branch was not moved.
        assert_eq!(git.branch_tip(&branch).await.unwrap(), Some(first));
    }

    // ---- first_parent_line ---------------------------------------------------------------------------------------

    #[tokio::test]
    async fn first_parent_line_lists_commits_oldest_first() {
        let fixture = Fixture::new();
        let git = fixture.git();
        let first = fixture.head();
        fixture.commit("second.txt", "second\n", "Second");
        let second = fixture.head();
        fixture.commit("third.txt", "third\n", "Third");
        let third = fixture.head();

        let line = git.first_parent_line(&third).await.unwrap();
        assert_eq!(line, vec![first, second, third], "oldest first");
    }

    // ---- re-grafting a rewritten branch: parents, dates, bounded lines, output limits, moves ----------------------

    /// Makes `side` from `main` with one commit, a commit on `main`, and a merge of `side` into `main`; returns the
    /// commit of `main` before the merge, the tip of `side` and the merge.
    fn merged_side(fixture: &Fixture) -> (CommitId, CommitId, CommitId) {
        raw(&fixture.repo, &["checkout", "-q", "-b", "side"]);
        fixture.commit("side.txt", "side\n", "Side");
        let side = fixture.head();
        raw(&fixture.repo, &["checkout", "-q", "main"]);
        fixture.commit("main.txt", "main\n", "Main");
        let main = fixture.head();
        raw(&fixture.repo, &["merge", "-q", "--no-ff", "-m", "Merge side", "side"]);
        (main, side, fixture.head())
    }

    #[tokio::test]
    async fn read_commit_metadata_reads_every_parent_of_a_merge() {
        let fixture = Fixture::new();
        let git = fixture.git();
        let (main, side, merge) = merged_side(&fixture);

        let meta = git.read_commit_metadata(&merge).await.unwrap();

        assert_eq!(meta.parents, vec![main, side]);
    }

    #[tokio::test]
    async fn commit_tree_with_metadata_keeps_the_other_parents_of_a_merge() {
        let fixture = Fixture::new();
        let git = fixture.git();
        let first = fixture.head();
        let (_, side, merge) = merged_side(&fixture);
        let meta = git.read_commit_metadata(&merge).await.unwrap();

        let recreated = git.commit_tree_with_metadata(&meta.tree, &first, &meta).await.unwrap();

        let parents = raw(&fixture.repo, &["log", "-1", "--format=%P", &recreated.to_string()]);
        assert_eq!(parents, format!("{first} {side}"));
    }

    #[tokio::test]
    async fn commit_tree_with_metadata_keeps_the_time_zones_of_the_dates() {
        let fixture = Fixture::new();
        std::fs::write(fixture.repo.join("zoned.txt"), "zoned\n").unwrap();
        raw(&fixture.repo, &["add", "zoned.txt"]);
        let output = Command::new("git")
            .args(["-c", "commit.gpgsign=false", "commit", "-q", "-m", "Zoned"])
            .current_dir(&fixture.repo)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Fixture Author")
            .env("GIT_AUTHOR_EMAIL", "fixture@example.com")
            .env("GIT_COMMITTER_NAME", "Fixture Author")
            .env("GIT_COMMITTER_EMAIL", "fixture@example.com")
            .env("GIT_AUTHOR_DATE", "1700000000 +0530")
            .env("GIT_COMMITTER_DATE", "1700000100 -0400")
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let zoned = fixture.head();
        let git = fixture.git();
        let meta = git.read_commit_metadata(&zoned).await.unwrap();

        let recreated = git.commit_tree_with_metadata(&meta.tree, &zoned, &meta).await.unwrap();

        assert_eq!(
            raw(
                &fixture.repo,
                &["log", "-1", "--date=raw", "--format=%ad|%cd", &recreated.to_string()]
            ),
            "1700000000 +0530|1700000100 -0400"
        );
    }

    #[tokio::test]
    async fn first_parent_line_after_lists_only_the_commits_after_the_given_one() {
        let fixture = Fixture::new();
        let git = fixture.git();
        let first = fixture.head();
        fixture.commit("second.txt", "second\n", "Second");
        let second = fixture.head();
        fixture.commit("third.txt", "third\n", "Third");
        let third = fixture.head();

        let line = git.first_parent_line_after(&third, Some(&first)).await.unwrap();

        assert_eq!(line, vec![second, third]);
    }

    #[tokio::test]
    async fn first_parent_line_after_leaves_out_the_commits_of_a_merged_branch() {
        let fixture = Fixture::new();
        let git = fixture.git();
        let first = fixture.head();
        let (main, _, merge) = merged_side(&fixture);

        let line = git.first_parent_line_after(&merge, Some(&first)).await.unwrap();

        assert_eq!(line, vec![main, merge]);
    }

    #[tokio::test]
    async fn first_parent_line_after_nothing_is_the_whole_line() {
        let fixture = Fixture::new();
        let git = fixture.git();
        let first = fixture.head();
        fixture.commit("second.txt", "second\n", "Second");
        let second = fixture.head();

        let line = git.first_parent_line_after(&second, None).await.unwrap();

        assert_eq!(line, vec![first, second]);
    }

    // Rule: an answer longer than the bytes that are kept is an error, not a cut answer.
    #[tokio::test]
    async fn the_readers_of_a_rewritten_branch_refuse_an_answer_longer_than_the_limit() {
        let fixture = Fixture::new();
        let head = fixture.head();
        let meta = fixture.git().read_commit_metadata(&head).await.unwrap();
        let git = fixture.git().with_limits(GitLimits {
            max_output_bytes: 8,
            ..GitLimits::default()
        });

        let results = [
            (GitOperation::TreeHash, git.tree_hash(&head).await.map(drop)),
            (
                GitOperation::ReadCommitMetadata,
                git.read_commit_metadata(&head).await.map(drop),
            ),
            (
                GitOperation::FirstParentLine,
                git.first_parent_line(&head).await.map(drop),
            ),
            (
                GitOperation::FirstParentLine,
                git.first_parent_line_after(&head, None).await.map(drop),
            ),
            (
                GitOperation::CommitTree,
                git.commit_tree_with_metadata(&meta.tree, &head, &meta).await.map(drop),
            ),
        ];

        for (expected, result) in results {
            assert!(
                matches!(&result, Err(GitError::OutputTooLong { operation, limit: 8 }) if *operation == expected),
                "{expected}: {result:?}"
            );
        }
    }

    #[tokio::test]
    async fn branch_move_from_if_tree_clean_moves_the_checked_out_branch() {
        let fixture = Fixture::new();
        let git = fixture.git();
        let first = fixture.head();
        let same_tree: CommitId = raw(
            &fixture.repo,
            &["commit-tree", "HEAD^{tree}", "-p", "HEAD", "-m", "Same tree"],
        )
        .parse()
        .unwrap();

        git.branch_move_from_if_tree_clean(&branch("main"), &first, &same_tree)
            .await
            .unwrap();

        assert_eq!(git.branch_tip(&branch("main")).await.unwrap(), Some(same_tree.clone()));
        assert_eq!(raw(&fixture.repo, &["rev-parse", "HEAD"]), same_tree.to_string());
        assert!(matches!(git.tree_state().await.unwrap(), TreeState::Clean));
    }

    #[tokio::test]
    async fn branch_move_from_if_tree_clean_refuses_a_branch_that_moved() {
        let fixture = Fixture::new();
        let git = fixture.git();
        let first = fixture.head();
        fixture.commit("second.txt", "second\n", "Second commit");
        let second = fixture.head();
        let moving = branch("test-move");
        git.branch_point(&moving, &second).await.unwrap();

        let result = git.branch_move_from_if_tree_clean(&moving, &first, &first).await;

        assert!(
            matches!(
                &result,
                Err(GitError::Failed {
                    operation: GitOperation::BranchMoveIfTreeClean,
                    ..
                })
            ),
            "{result:?}"
        );
        assert_eq!(git.branch_tip(&moving).await.unwrap(), Some(second));
    }

    #[tokio::test]
    async fn git_dir_returns_the_worktree_admin_dir_distinct_from_common_dir() {
        let fixture = Fixture::new();
        let git = fixture.git();
        let wt_dir = fixture.sibling("linked-wt");
        git.worktree_add(
            &abs(&wt_dir),
            &WorktreeBranch::New {
                branch: branch("linked-branch"),
                start: Revision::Branch(branch("main")),
            },
        )
        .await
        .unwrap();

        let wt_git = isolated(&wt_dir, agent_identity());
        let common = wt_git.common_dir().await.unwrap();
        let dir = wt_git.git_dir().await.unwrap();

        assert!(dir.is_absolute(), "expected absolute git_dir: {}", dir.display());
        assert_ne!(dir, common, "linked worktree git_dir must differ from common_dir");
        assert!(
            dir.starts_with(common.join("worktrees")),
            "expected {} under {}/worktrees",
            dir.display(),
            common.display()
        );
    }
}
