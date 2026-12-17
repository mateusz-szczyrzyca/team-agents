//! Removal of leftover verification checkouts below `AGENTS_HOME/verify/<task>/` at daemon start and of a task's verify
//! directory when the task ends.

use std::path::{Path, PathBuf};
use std::str::FromStr;

use agent_core::config::{AbsolutePath, InvalidValue, RepoName};
use agent_core::ids::TaskId;
use agent_core::log::LogEvent;
use agent_runtime::disk::{DirectorySizeError, directory_size};
use agent_runtime::git::{Git, GitError, RemoveMode};
use agent_runtime::process::error_chain;
use agent_runtime::store::Home;
use agent_runtime::verification::{self, VerificationError};

use super::Owner;
use super::check_checkout::verification_identity;

/// Why a verification checkout or a task's verify directory was removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RemovalReason {
    /// A leftover checkout removed by the sweep at daemon start.
    Startup,
    /// A task's verify directory removed when the task ended.
    TaskEnded,
}

impl RemovalReason {
    /// The stable value of the `reason` field of `verify_checkout_removed`.
    const fn as_str(self) -> &'static str {
        match self {
            Self::Startup => "startup",
            Self::TaskEnded => "task_ended",
        }
    }
}

/// Why a leftover verification path could not be removed.
#[derive(Debug, thiserror::Error)]
enum CleanupError {
    /// A path is not UTF-8.
    #[error("path is not UTF-8: {0:?}")]
    NotUtf8(PathBuf),
    /// A path is not absolute.
    #[error("path is not absolute: {0:?}")]
    NotAbsolute(PathBuf, #[source] InvalidValue),
    /// A filesystem operation failed.
    #[error("cannot {0} {1:?}")]
    Io(&'static str, PathBuf, #[source] std::io::Error),
    /// A git worktree operation failed.
    #[error("cannot {0} the worktree {1:?}")]
    Git(&'static str, PathBuf, #[source] GitError),
    /// Measuring a directory failed.
    #[error("cannot measure {0:?}")]
    Measure(PathBuf, #[source] DirectorySizeError),
    /// The blocking measurement worker failed.
    #[error("cannot join the measure of {0:?}")]
    Worker(PathBuf, #[source] tokio::task::JoinError),
    /// Removing a directory failed.
    #[error("cannot remove {0:?}")]
    Remove(PathBuf, #[source] VerificationError),
}

impl Owner {
    /// Sweeps every directory under `AGENTS_HOME/verify/` except `census` at daemon start: each child checkout directory
    /// (`check-*` or a number) is removed, with its git worktree registration when the task's repository is known, and an
    /// empty task verify directory is removed too. Failures are logged and never fail the start.
    pub(super) async fn sweep_verify_checkouts(&self) {
        let home = self.parts.store.home();
        let verify = home.root().join("verify");
        let directories = match read_dir_sorted(&verify).await {
            Ok(Some(directories)) => directories,
            Ok(None) => return,
            Err(error) => return log_failure("verify", &verify, &error),
        };
        for directory in directories {
            let Some(name) = directory.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if name == "census" {
                continue;
            }
            match is_dir(&directory).await {
                Ok(true) => {}
                Ok(false) => continue,
                Err(error) => {
                    log_failure(name, &directory, &error);
                    continue;
                }
            }
            let task = match name.parse::<TaskId>() {
                Ok(task) => Some(task),
                // A directory whose name is not a task id has no known repository.
                Err(_) => None,
            };
            let repo = task
                .as_ref()
                .and_then(|task| self.parts.state.find_task(task))
                .map(|found| found.team.repo().clone());
            let checkout = match (repo.as_ref(), task.as_ref()) {
                (Some(repo), Some(task)) => repository_for(home, repo, task).await,
                _ => None,
            };
            let git = checkout.map(|checkout| Git::new(checkout, verification_identity()));
            sweep_task_directory(&directory, name, task.as_ref(), git.as_ref()).await;
        }
    }
}
/// Removes the verify directory of `task` when the task ends, logging each removal or failure.
pub(super) async fn remove_task_verify_directory(home: &Home, task: &TaskId, repo: Option<&RepoName>) {
    let directory = home.root().join("verify").join(task.as_str());
    let git = match repo {
        Some(repo) => repository_for(home, repo, task)
            .await
            .map(|checkout| Git::new(checkout, verification_identity())),
        None => None,
    };
    match remove_task_directory(&directory, task, git.as_ref()).await {
        Ok(Some(bytes)) => log_removed(task.as_str(), &directory, bytes, RemovalReason::TaskEnded),
        Ok(None) => {}
        Err(error) => log_failure(task.as_str(), &directory, &error),
    }
}
async fn sweep_task_directory(directory: &Path, label: &str, task: Option<&TaskId>, git: Option<&Git>) {
    let children = match read_dir_sorted(directory).await {
        Ok(Some(children)) => children,
        Ok(None) => return,
        Err(error) => return log_failure(label, directory, &error),
    };
    let mut failed = false;
    let mut removed_any = false;
    for child in children {
        let Some(name) = child.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if !is_checkout_name(name) {
            continue;
        }
        match remove_startup_child(&child, task, git).await {
            Ok(Some(bytes)) => {
                removed_any = true;
                log_removed(label, &child, bytes, RemovalReason::Startup);
            }
            Ok(None) => {}
            Err(error) => {
                failed = true;
                log_failure(label, &child, &error);
            }
        }
    }
    if removed_any
        && let Some(git) = git
        && let Err(source) = git.worktree_prune().await
    {
        log_failure(
            label,
            directory,
            &CleanupError::Git("prune", directory.to_path_buf(), source),
        );
    }
    if !failed {
        match read_dir_sorted(directory).await {
            Ok(Some(children)) if children.is_empty() => {
                if let Err(error) = remove_tree(directory).await {
                    log_failure(label, directory, &error);
                }
            }
            Ok(_) => {}
            Err(error) => log_failure(label, directory, &error),
        }
    }
}
async fn remove_startup_child(
    child: &Path,
    task: Option<&TaskId>,
    git: Option<&Git>,
) -> Result<Option<u64>, CleanupError> {
    if !is_dir(child).await? {
        return Ok(None);
    }
    let bytes = measure(child).await?;
    remove_child(child, task, git).await?;
    Ok(Some(bytes))
}
async fn remove_task_directory(
    directory: &Path,
    task: &TaskId,
    git: Option<&Git>,
) -> Result<Option<u64>, CleanupError> {
    match tokio::fs::symlink_metadata(directory).await {
        Ok(metadata) if metadata.is_dir() => {}
        Ok(_) => return Ok(None),
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => return Err(CleanupError::Io("inspect", directory.to_path_buf(), source)),
    }
    let bytes = measure(directory).await?;
    let children = read_dir_sorted(directory).await?.unwrap_or_default();
    for child in children {
        if is_dir(&child).await? {
            remove_child(&child, Some(task), git).await?;
        }
    }
    remove_tree(directory).await?;
    if let Some(git) = git
        && let Err(source) = git.worktree_prune().await
    {
        return Err(CleanupError::Git("prune", directory.to_path_buf(), source));
    }
    Ok(Some(bytes))
}
async fn remove_child(child: &Path, task: Option<&TaskId>, git: Option<&Git>) -> Result<(), CleanupError> {
    if let Some(git) = git
        && let Some(worktree) = worktree_in(child, task).await?
    {
        let path = absolute(&worktree)?;
        git.worktree_remove(&path, RemoveMode::Force)
            .await
            .map_err(|source| CleanupError::Git("remove", worktree, source))?;
    }
    remove_tree(child).await
}
async fn worktree_in(child: &Path, task: Option<&TaskId>) -> Result<Option<PathBuf>, CleanupError> {
    if let Some(task) = task {
        let inner = child.join(task.as_str());
        if has_git_entry(&inner).await? {
            return Ok(Some(inner));
        }
    }
    Ok(has_git_entry(child).await?.then(|| child.to_path_buf()))
}
fn is_checkout_name(name: &str) -> bool {
    name.starts_with("check-") || (!name.is_empty() && name.bytes().all(|byte| byte.is_ascii_digit()))
}
async fn repository_for(home: &Home, repo: &RepoName, task: &TaskId) -> Option<AbsolutePath> {
    let worktree = home.worktree_dir(repo, task);
    match has_git_entry(&worktree).await {
        Ok(true) => match absolute(&worktree) {
            Ok(path) => return Some(path),
            Err(error) => log_failure(task.as_str(), &worktree, &error),
        },
        Ok(false) => {}
        Err(error) => log_failure(task.as_str(), &worktree, &error),
    }
    if let Some(checkout) = saved_checkout(home, repo, task).await {
        return Some(checkout);
    }
    let directory = home.worktrees_dir().join(repo.as_str());
    let candidates = match read_dir_sorted(&directory).await {
        Ok(Some(candidates)) => candidates,
        Ok(None) => return None,
        Err(error) => {
            log_failure(task.as_str(), &directory, &error);
            return None;
        }
    };
    for candidate in candidates {
        match has_git_entry(&candidate).await {
            Ok(true) => match absolute(&candidate) {
                Ok(path) => return Some(path),
                Err(error) => log_failure(task.as_str(), &candidate, &error),
            },
            Ok(false) => {}
            Err(error) => log_failure(task.as_str(), &candidate, &error),
        }
    }
    None
}
async fn saved_checkout(home: &Home, repo: &RepoName, task: &TaskId) -> Option<AbsolutePath> {
    let file = home.snapshot_checkout_file(repo);
    let text = match tokio::fs::read_to_string(&file).await {
        Ok(text) => text,
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => return None,
        Err(source) => {
            log_failure(task.as_str(), &file, &CleanupError::Io("read", file.clone(), source));
            return None;
        }
    };
    let checkout = match AbsolutePath::from_str(text.trim_end()) {
        Ok(checkout) => checkout,
        Err(source) => {
            log_failure(task.as_str(), &file, &CleanupError::NotAbsolute(file.clone(), source));
            return None;
        }
    };
    match tokio::fs::try_exists(checkout.as_path()).await {
        Ok(true) => Some(checkout),
        Ok(false) => None,
        Err(source) => {
            log_failure(
                task.as_str(),
                checkout.as_path(),
                &CleanupError::Io("inspect", checkout.as_path().to_path_buf(), source),
            );
            None
        }
    }
}
async fn read_dir_sorted(path: &Path) -> Result<Option<Vec<PathBuf>>, CleanupError> {
    let mut entries = match tokio::fs::read_dir(path).await {
        Ok(entries) => entries,
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => return Err(CleanupError::Io("list", path.to_path_buf(), source)),
    };
    let mut paths = Vec::new();
    while let Some(entry) = entries
        .next_entry()
        .await
        .map_err(|source| CleanupError::Io("list", path.to_path_buf(), source))?
    {
        paths.push(entry.path());
    }
    paths.sort();
    Ok(Some(paths))
}
async fn is_dir(path: &Path) -> Result<bool, CleanupError> {
    match tokio::fs::symlink_metadata(path).await {
        Ok(metadata) => Ok(metadata.is_dir()),
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(CleanupError::Io("inspect", path.to_path_buf(), source)),
    }
}
async fn has_git_entry(path: &Path) -> Result<bool, CleanupError> {
    match tokio::fs::symlink_metadata(path.join(".git")).await {
        Ok(_) => Ok(true),
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(CleanupError::Io("inspect", path.to_path_buf(), source)),
    }
}
async fn measure(path: &Path) -> Result<u64, CleanupError> {
    let owned = path.to_path_buf();
    let measured = tokio::task::spawn_blocking(move || directory_size(&owned))
        .await
        .map_err(|source| CleanupError::Worker(path.to_path_buf(), source))?;
    measured.map_err(|source| CleanupError::Measure(path.to_path_buf(), source))
}
async fn remove_tree(path: &Path) -> Result<(), CleanupError> {
    verification::remove_verification_tree(path.to_path_buf())
        .await
        .map_err(|source| CleanupError::Remove(path.to_path_buf(), source))
}
fn absolute(path: &Path) -> Result<AbsolutePath, CleanupError> {
    let text = path.to_str().ok_or_else(|| CleanupError::NotUtf8(path.to_path_buf()))?;
    AbsolutePath::from_str(text).map_err(|source| CleanupError::NotAbsolute(path.to_path_buf(), source))
}
fn log_removed(task: &str, path: &Path, bytes: u64, reason: RemovalReason) {
    tracing::info!(
        event = LogEvent::VerifyCheckoutRemoved.as_str(),
        task = %task,
        path = %path.display(),
        bytes = bytes,
        reason = reason.as_str(),
        "verification checkout removed"
    );
}
fn log_failure(task: &str, path: &Path, error: &CleanupError) {
    tracing::warn!(
        event = LogEvent::GitCallFailed.as_str(),
        task = %task,
        path = %path.display(),
        error = %error_chain(error),
        "cannot remove the verification checkout"
    );
}
