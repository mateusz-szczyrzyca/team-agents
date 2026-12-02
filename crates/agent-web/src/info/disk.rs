//! What the `/info` page reads from the disk: the repositories whose worktrees are in the worktrees directory, with their
//! local branches. Read-only: git runs in the worktrees and nothing is written.

use std::ffi::OsStr;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use agent_runtime::github::RepoSlug;
use agent_runtime::store::Home;

use crate::info::{BranchListError, LocalBranch, LocalBranches, order_branches, parse_branches};
use crate::worktrees::{self, MeasureError};

/// How long one git command on the disk may run before it is killed and the page reports it.
const GIT_TIMEOUT: Duration = Duration::from_secs(10);

/// The format of `git for-each-ref`: name, commit time in seconds, short commit ID and subject, tab-separated.
const BRANCH_FORMAT: &str = "--format=%(refname:short)%09%(committerdate:unix)%09%(objectname:short)%09%(subject)";

/// A repository whose worktrees are on disk, as the page shows it.
#[derive(Debug, Clone)]
pub(crate) struct Repository {
    /// The name of the repository: the directory of its worktrees in the worktrees directory.
    pub(crate) name: String,
    /// The root of the repository: the directory that holds its `.git`.
    pub(crate) path: PathBuf,
    /// The git directory of the repository, shared by all its worktrees.
    pub(crate) git_dir: PathBuf,
    /// The repository on GitHub, when its origin names one; `None` for any other origin, or none.
    pub(crate) github: Option<RepoSlug>,
    /// The local branches, newest last commit first, or why git could not list them.
    pub(crate) branches: LocalBranches,
}

/// One directory of the worktrees directory, as the page shows it: the checkout git read, or the reason git could not
/// read it. A failed read is a line of its own, so the other repositories are still shown.
#[derive(Debug, Clone)]
pub(crate) enum Found {
    /// A checkout that git read.
    Checkout(Repository),
    /// A directory whose checkout git could not read; the page shows `reason` in its place.
    Unreadable {
        /// The name of the repository: the directory of its worktrees in the worktrees directory.
        name: String,
        /// The worktree directory that could not be read.
        path: PathBuf,
        /// What went wrong, with the causes, for the human.
        reason: String,
    },
}

/// Why the repositories on disk cannot be read as a whole.
#[derive(Debug, thiserror::Error)]
pub(crate) enum DiskError {
    /// A directory of the worktrees cannot be listed.
    #[error("cannot list the directory {path:?}")]
    Directory {
        /// The directory that was listed.
        path: PathBuf,
        /// Why the listing failed.
        source: io::Error,
    },
    /// An entry of a directory cannot be looked at.
    #[error("cannot look at {path:?}")]
    Entry {
        /// The path that was looked at.
        path: PathBuf,
        /// Why it could not be looked at.
        source: io::Error,
    },
    /// git cannot be run or did not finish in time.
    #[error("cannot run git")]
    Git(#[source] MeasureError),
    /// git ran in a worktree and failed where it should not have.
    #[error("git {command} failed in {path:?}")]
    Failed {
        /// The git command that failed, by name.
        command: &'static str,
        /// The worktree it ran in.
        path: PathBuf,
    },
    /// The output of git is not text.
    #[error("git prints text that is not UTF-8 in {path:?}")]
    Text {
        /// The worktree it ran in.
        path: PathBuf,
        /// Why the text was refused.
        source: std::string::FromUtf8Error,
    },
    /// The branches of a repository cannot be read.
    #[error("cannot read the branches of {path:?}")]
    Branches {
        /// The worktree the branches were read in.
        path: PathBuf,
        /// What is wrong with the list.
        source: BranchListError,
    },
    /// The git directory has no parent to be the root of the repository.
    #[error("the git directory {path:?} has no parent directory")]
    NoRoot {
        /// The git directory.
        path: PathBuf,
    },
}

/// The repositories whose worktrees are in the worktrees directory of `home`: one per directory there, sorted by name.
/// A directory without a worktree that is a git checkout is skipped. A missing worktrees directory has no repositories.
/// A directory whose checkout git cannot read is a [`Found::Unreadable`] entry, not an error of the whole list.
///
/// # Errors
/// [`DiskError`] for the worktrees directory that cannot be listed.
pub(crate) fn repositories(home: &Home) -> Result<Vec<Found>, DiskError> {
    let root = home.worktrees_dir();
    let names = match subdirectories(&root) {
        Ok(names) => names,
        // No worktree has been made yet: there is no repository to show.
        Err(DiskError::Directory { source, .. }) if source.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(error),
    };
    let mut repos = Vec::new();
    for dir in names {
        // A directory whose name is not UTF-8 is not one the harness makes: it is skipped.
        let Some(name) = dir.file_name().and_then(OsStr::to_str).map(str::to_owned) else {
            continue;
        };
        match first_checkout(&dir, name.clone()) {
            Ok(Some(repo)) => repos.push(Found::Checkout(repo)),
            // A directory with no checkout in it is not a repository: nothing to show for it.
            Ok(None) => {}
            // One repository that git cannot read is a line of the page; the others are still shown.
            Err(error) => repos.push(Found::Unreadable {
                name,
                path: dir,
                reason: chain(&error),
            }),
        }
    }
    Ok(repos)
}

/// The repository of the first worktree of `dir` that is a git checkout, if any.
fn first_checkout(dir: &Path, name: String) -> Result<Option<Repository>, DiskError> {
    for worktree in subdirectories(dir)? {
        let Some(git_dir) = common_git_dir(&worktree)? else {
            continue;
        };
        let path = git_dir
            .parent()
            .map(Path::to_path_buf)
            .ok_or_else(|| DiskError::NoRoot { path: git_dir.clone() })?;
        let github = origin_on_github(&worktree)?;
        // A repository whose branches git cannot list is a line on the page: the other repositories are still shown.
        let branches = match local_branches(&worktree) {
            Ok(branches) => LocalBranches::Listed(branches),
            Err(error) => LocalBranches::Unavailable { reason: chain(&error) },
        };
        return Ok(Some(Repository {
            name,
            path,
            git_dir,
            github,
            branches,
        }));
    }
    Ok(None)
}

/// The git directory shared by the worktree at `worktree`, or `None` when the directory is not a git checkout.
fn common_git_dir(worktree: &Path) -> Result<Option<PathBuf>, DiskError> {
    // A directory without a `.git` entry is not a checkout, and git is not asked about it: rev-parse answers the same
    // failure for a broken checkout, which must be a line of the page, not a directory that is silently skipped.
    let marker = worktree.join(".git");
    match std::fs::symlink_metadata(&marker) {
        Ok(_) => {}
        Err(source) if source.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(DiskError::Entry { path: marker, source });
        }
    }
    let output = git(worktree, &["rev-parse", "--path-format=absolute", "--git-common-dir"])?;
    if !output.status.success() {
        return Err(DiskError::Failed {
            command: "rev-parse",
            path: worktree.to_owned(),
        });
    }
    Ok(Some(path_of(&output.stdout)))
}

/// The repository named by the origin of the checkout at `worktree`, when it is a GitHub repository. An origin that is
/// not set, or not a GitHub address, is `None`: the page says so for the repository.
fn origin_on_github(worktree: &Path) -> Result<Option<RepoSlug>, DiskError> {
    let output = git(worktree, &["config", "--get", "remote.origin.url"])?;
    // Exit status 1 is git's answer for a key that is not set: no origin, so no GitHub repository. Any other failure
    // is git's, and the repository is a line of the page rather than a repository without an origin.
    match output.status.code() {
        Some(0) => {}
        Some(1) => return Ok(None),
        _ => {
            return Err(DiskError::Failed {
                command: "config",
                path: worktree.to_owned(),
            });
        }
    }
    let url = String::from_utf8(output.stdout).map_err(|source| DiskError::Text {
        path: worktree.to_owned(),
        source,
    })?;
    Ok(RepoSlug::from_remote_url(url.trim()).ok())
}

/// The message of `error` and of every cause under it, joined by a colon.
fn chain(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut cause = error.source();
    while let Some(next) = cause {
        text.push_str(": ");
        text.push_str(&next.to_string());
        cause = next.source();
    }
    text
}

/// The local branches of the checkout at `worktree`, newest last commit first.
fn local_branches(worktree: &Path) -> Result<Vec<LocalBranch>, DiskError> {
    let output = git(worktree, &["for-each-ref", BRANCH_FORMAT, "refs/heads"])?;
    if !output.status.success() {
        return Err(DiskError::Failed {
            command: "for-each-ref",
            path: worktree.to_owned(),
        });
    }
    let text = String::from_utf8(output.stdout).map_err(|source| DiskError::Text {
        path: worktree.to_owned(),
        source,
    })?;
    let mut branches = parse_branches(&text).map_err(|source| DiskError::Branches {
        path: worktree.to_owned(),
        source,
    })?;
    order_branches(&mut branches);
    Ok(branches)
}

/// Runs git with `arguments` in `worktree` under the disk's time limit.
fn git(worktree: &Path, arguments: &[&str]) -> Result<worktrees::GitOutput, DiskError> {
    worktrees::git(worktree, arguments, GIT_TIMEOUT).map_err(DiskError::Git)
}

/// The path that git printed on its first line, as bytes: a path is not required to be UTF-8 on this system.
fn path_of(stdout: &[u8]) -> PathBuf {
    let trimmed = stdout.strip_suffix(b"\n").unwrap_or(stdout);
    PathBuf::from(OsStr::from_bytes(trimmed))
}

/// The directories directly in `dir`, sorted by name. Links are not followed, so no git runs outside the directory.
fn subdirectories(dir: &Path) -> Result<Vec<PathBuf>, DiskError> {
    let listing = |source| DiskError::Directory {
        path: dir.to_owned(),
        source,
    };
    let entries = std::fs::read_dir(dir).map_err(listing)?;
    let mut found = Vec::new();
    for entry in entries {
        let entry = entry.map_err(listing)?;
        if entry.file_type().map_err(listing)?.is_dir() {
            found.push(entry.path());
        }
    }
    found.sort();
    Ok(found)
}
