//! Removal of leftover verification checkouts below `AGENTS_HOME/verify/<task>/` and of an ended task's verify directory.
use std::path::{Path, PathBuf};
use std::str::FromStr;

use agent_core::config::{AbsolutePath, InvalidValue, RepoName};
use agent_core::ids::TaskId;
use agent_core::log::LogEvent;
use agent_runtime::disk::{DirectorySizeError, directory_size};
use agent_runtime::git::task::TaskGit;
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
    /// Removing a directory failed.
    #[error("cannot remove {0:?}")]
    Remove(PathBuf, #[source] VerificationError),
}
/// The result of a cleanup operation.
type Cleanup<T> = Result<T, CleanupError>;
impl Owner {
    /// Sweeps every directory under `AGENTS_HOME/verify/` except `census` and `check-build` at daemon start: each
    /// `check-*` or numeric child is removed with its worktree registration when the repository is known, and an empty
    /// task verify directory is removed too; failures never fail the start.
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
            if matches!(name, "census" | "check-build") {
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
            let Ok(task) = name.parse::<TaskId>() else {
                sweep_task_directory(&directory, name, None, None).await;
                continue;
            };
            let repo = self.parts.state.find_task(&task).map(|found| found.team.repo().clone());
            let git = match repo.as_ref() {
                Some(repo) => repository_for(home, repo, &task)
                    .await
                    .map(|checkout| self.git_for_checkout(&checkout, verification_identity())),
                None => None,
            };
            sweep_task_directory(&directory, name, Some(&task), git.as_ref()).await;
        }
    }
}
/// Removes the verify directory of `task` when the task ends, logging each removal or failure.
pub(super) async fn remove_task_verify_directory(home: &Home, git: &TaskGit, task: &TaskId, repo: Option<&RepoName>) {
    let directory = home.root().join("verify").join(task.as_str());
    let git = match repo {
        Some(repo) => repository_for(home, repo, task)
            .await
            .map(|checkout| git_for_checkout(home, git, &checkout)),
        None => None,
    };
    match remove_task_directory(&directory, task, git.as_ref()).await {
        Ok(Some(bytes)) => log_removed(task.as_str(), &directory, bytes, RemovalReason::TaskEnded),
        Ok(None) => {}
        Err(error) => log_failure(task.as_str(), &directory, &error),
    }
}
fn git_for_checkout(home: &Home, task_git: &TaskGit, checkout: &AbsolutePath) -> Git {
    match home.worktree_of(checkout.as_path()) {
        Some((_repo, task)) => task_git.git(&task, checkout, verification_identity()),
        None => task_git.checkout(checkout.clone(), verification_identity()),
    }
}
async fn prune_worktrees(git: Option<&Git>, label: &str, directory: &Path) {
    if let Some(git) = git
        && let Err(source) = git.worktree_prune().await
    {
        log_failure(
            label,
            directory,
            &CleanupError::Git("prune", directory.to_path_buf(), source),
        );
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
        if !child
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(is_checkout_name)
        {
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
    prune_worktrees(git.filter(|_| removed_any), label, directory).await;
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
async fn remove_startup_child(child: &Path, task: Option<&TaskId>, git: Option<&Git>) -> Cleanup<Option<u64>> {
    if !is_dir(child).await? {
        return Ok(None);
    }
    let bytes = measure(child).await?;
    Ok(remove_child(child, task, git).await?.then_some(bytes))
}
async fn remove_task_directory(directory: &Path, task: &TaskId, git: Option<&Git>) -> Cleanup<Option<u64>> {
    if !is_dir(directory).await? {
        return Ok(None);
    }
    let bytes = measure(directory).await?;
    let children = read_dir_sorted(directory).await?.unwrap_or_default();
    let mut failed = false;
    let mut removed_any = false;
    for child in children {
        match remove_child(&child, Some(task), git).await {
            Ok(true) => removed_any = true,
            Ok(false) => {}
            Err(error) => {
                failed = true;
                log_failure(task.as_str(), &child, &error);
            }
        }
    }
    prune_worktrees(git.filter(|_| removed_any), task.as_str(), directory).await;
    if failed {
        return Ok(None);
    }
    remove_tree(directory).await?;
    Ok(Some(bytes))
}
async fn remove_child(child: &Path, task: Option<&TaskId>, git: Option<&Git>) -> Cleanup<bool> {
    if !is_dir(child).await? {
        return Ok(false);
    }
    verification::restore_owner_access(child)
        .await
        .map_err(|source| CleanupError::Remove(child.to_path_buf(), source))?;
    if let Some(git) = git
        && let Some(worktree) = worktree_in(child, task).await?
    {
        let path = absolute(&worktree)?;
        let dotgit_present = has_git_entry(&worktree).await?;
        match git.worktree_remove(&path, RemoveMode::Force).await {
            Ok(()) => {}
            Err(GitError::Failed { .. }) if dotgit_present => return remove_tree(child).await.map(|()| true),
            Err(source) => return Err(CleanupError::Git("remove", worktree, source)),
        }
    }
    remove_tree(child).await?;
    Ok(true)
}
async fn worktree_in(child: &Path, task: Option<&TaskId>) -> Cleanup<Option<PathBuf>> {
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
    if let Some(checkout) = saved_checkout(home, repo, task).await {
        return Some(checkout);
    }
    if let Some(checkout) = existing_checkout(task, &home.worktree_dir(repo, task)).await {
        return Some(checkout);
    }
    let directory = home.worktrees_dir().join(repo.as_str());
    let candidates = match read_dir_sorted(&directory).await {
        Ok(Some(candidates)) => candidates,
        Ok(None) => return None,
        Err(error) => return log_error(task.as_str(), &directory, Err(error)),
    };
    for candidate in candidates {
        if let Some(checkout) = existing_checkout(task, &candidate).await {
            return Some(checkout);
        }
    }
    None
}
async fn existing_checkout(task: &TaskId, path: &Path) -> Option<AbsolutePath> {
    match has_git_entry(path).await {
        Ok(true) => log_error(task.as_str(), path, absolute(path)),
        Ok(false) => None,
        Err(error) => log_error(task.as_str(), path, Err(error)),
    }
}
async fn saved_checkout(home: &Home, repo: &RepoName, task: &TaskId) -> Option<AbsolutePath> {
    let task = task.as_str();
    let file = home.snapshot_checkout_file(repo);
    let text = match tokio::fs::read_to_string(&file).await {
        Ok(text) => text,
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => return None,
        Err(source) => return log_error(task, &file, Err(CleanupError::Io("read", file.clone(), source))),
    };
    let path =
        AbsolutePath::from_str(text.trim_end()).map_err(|source| CleanupError::NotAbsolute(file.clone(), source));
    let checkout = log_error(task, &file, path)?;
    let exists = tokio::fs::try_exists(checkout.as_path()).await;
    let exists = exists.map_err(|source| CleanupError::Io("inspect", checkout.as_path().to_path_buf(), source));
    log_error(task, checkout.as_path(), exists)?.then_some(checkout)
}
fn log_error<T>(task: &str, path: &Path, result: Cleanup<T>) -> Option<T> {
    match result {
        Ok(value) => Some(value),
        Err(error) => {
            log_failure(task, path, &error);
            None
        }
    }
}
async fn read_dir_sorted(path: &Path) -> Cleanup<Option<Vec<PathBuf>>> {
    let fail = |source| CleanupError::Io("list", path.to_path_buf(), source);
    let mut entries = match tokio::fs::read_dir(path).await {
        Ok(entries) => entries,
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => return Err(fail(source)),
    };
    let mut paths = Vec::new();
    while let Some(entry) = entries.next_entry().await.map_err(fail)? {
        paths.push(entry.path());
    }
    paths.sort();
    Ok(Some(paths))
}
async fn is_dir(path: &Path) -> Cleanup<bool> {
    match tokio::fs::symlink_metadata(path).await {
        Ok(metadata) => Ok(metadata.is_dir()),
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(CleanupError::Io("inspect", path.to_path_buf(), source)),
    }
}
async fn has_git_entry(path: &Path) -> Cleanup<bool> {
    match tokio::fs::symlink_metadata(path.join(".git")).await {
        Ok(_) => Ok(true),
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(CleanupError::Io("inspect", path.to_path_buf(), source)),
    }
}
async fn measure(path: &Path) -> Cleanup<u64> {
    verification::restore_owner_access(path)
        .await
        .map_err(|source| CleanupError::Remove(path.to_path_buf(), source))?;
    let owned = path.to_path_buf();
    match tokio::task::spawn_blocking(move || directory_size(&owned)).await {
        Ok(Ok(bytes)) => Ok(bytes),
        Ok(Err(DirectorySizeError::ReadDir { source, .. } | DirectorySizeError::Metadata { source, .. }))
            if source.kind() == std::io::ErrorKind::NotFound =>
        {
            Ok(0)
        }
        Ok(Err(source)) => Err(CleanupError::Measure(path.to_path_buf(), source)),
        Err(source) => Err(CleanupError::Remove(
            path.to_path_buf(),
            VerificationError::Worker { source },
        )),
    }
}
async fn remove_tree(path: &Path) -> Cleanup<()> {
    verification::remove_verification_tree(path)
        .await
        .map_err(|source| CleanupError::Remove(path.to_path_buf(), source))
}
fn absolute(path: &Path) -> Cleanup<AbsolutePath> {
    let text = path.to_str().ok_or_else(|| CleanupError::NotUtf8(path.to_path_buf()))?;
    AbsolutePath::from_str(text).map_err(|source| CleanupError::NotAbsolute(path.to_path_buf(), source))
}
fn log_removed(task: &str, path: &Path, bytes: u64, reason: RemovalReason) {
    tracing::info!(event = LogEvent::VerifyCheckoutRemoved.as_str(), task = %task, path = %path.display(), bytes = bytes,
        reason = reason.as_str(), "verification checkout removed");
}
fn log_failure(task: &str, path: &Path, error: &CleanupError) {
    tracing::warn!(event = LogEvent::GitCallFailed.as_str(), task = %task, path = %path.display(), error = %error_chain(error),
        "cannot remove the verification checkout");
}
