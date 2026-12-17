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
    /// A path is not UTF-8, so git cannot be given it.
    #[error("path is not UTF-8: {path:?}")]
    NotUtf8 {
        /// The path that cannot be named.
        path: PathBuf,
    },
    /// A path is not absolute.
    #[error("path is not absolute: {path:?}")]
    NotAbsolute {
        /// The relative path.
        path: PathBuf,
        /// Why the path is not absolute.
        #[source]
        source: InvalidValue,
    },
    /// Inspecting a path failed.
    #[error("cannot inspect {path:?}")]
    Inspect {
        /// The path inspected.
        path: PathBuf,
        /// The OS failure.
        #[source]
        source: std::io::Error,
    },
    /// Reading a directory or a file failed.
    #[error("cannot read {path:?}")]
    Read {
        /// The path read.
        path: PathBuf,
        /// The OS failure.
        #[source]
        source: std::io::Error,
    },
    /// Removing the git worktree registration failed.
    #[error("cannot remove the worktree {path:?}")]
    Worktree {
        /// The worktree path given to git.
        path: PathBuf,
        /// Git's failure.
        #[source]
        source: GitError,
    },
    /// Pruning stale git worktree registrations failed.
    #[error("cannot prune the worktrees of {repository:?}")]
    Prune {
        /// The repository whose worktrees were pruned.
        repository: PathBuf,
        /// Git's failure.
        #[source]
        source: GitError,
    },
    /// Removing the directory tree failed.
    #[error("cannot remove the verification directory {path:?}")]
    Remove {
        /// The directory that could not be removed.
        path: PathBuf,
        /// The verification cleanup failure.
        #[source]
        source: VerificationError,
    },
    /// Measuring the directory before removing it failed.
    #[error("cannot measure the verification directory {path:?}")]
    Measure {
        /// The directory measured.
        path: PathBuf,
        /// The size failure.
        #[source]
        source: DirectorySizeError,
    },
    /// The blocking measurement worker did not finish.
    #[error("the measurement of {path:?} did not finish")]
    MeasureWorker {
        /// The directory measured.
        path: PathBuf,
        /// The task failure.
        #[source]
        source: tokio::task::JoinError,
    },
}

impl Owner {
    /// Sweeps every directory under `AGENTS_HOME/verify/` except `census` at daemon start: each child checkout directory
    /// (`check-*` or a number) is removed, with its git worktree registration when the task's repository is known, and an
    /// empty task verify directory is removed too. Failures are logged and never fail the start.
    pub(super) async fn sweep_verify_checkouts(&self) {
        let home = self.parts.store.home();
        let verify = home.root().join("verify");
        let mut entries = match tokio::fs::read_dir(&verify).await {
            Ok(entries) => entries,
            Err(source) if source.kind() == std::io::ErrorKind::NotFound => return,
            Err(source) => {
                log_failure(
                    "verify",
                    &verify,
                    &CleanupError::Read {
                        path: verify.clone(),
                        source,
                    },
                );
                return;
            }
        };
        let mut directories = Vec::new();
        loop {
            match entries.next_entry().await {
                Ok(Some(entry)) => {
                    let path = entry.path();
                    match entry.file_type().await {
                        Ok(kind) if kind.is_dir() => directories.push(path),
                        Ok(_) => {}
                        Err(source) => log_failure(
                            "verify",
                            &path,
                            &CleanupError::Inspect {
                                path: path.clone(),
                                source,
                            },
                        ),
                    }
                }
                Ok(None) => break,
                Err(source) => {
                    log_failure(
                        "verify",
                        &verify,
                        &CleanupError::Read {
                            path: verify.clone(),
                            source,
                        },
                    );
                    break;
                }
            }
        }
        directories.sort();
        for directory in directories {
            let Some(name) = directory.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if name == "census" {
                continue;
            }
            let task = name.parse::<TaskId>().ok();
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

/// Removes a task's verify directory and its leftover checkouts in the background when the task ends, logging a failure
/// as a warning and never failing the change of status.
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

/// Sweeps one `verify/<name>/` directory: removes its checkout children and then the directory itself when it is empty.
async fn sweep_task_directory(directory: &Path, label: &str, task: Option<&TaskId>, git: Option<&Git>) {
    let mut entries = match tokio::fs::read_dir(directory).await {
        Ok(entries) => entries,
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => return,
        Err(source) => {
            log_failure(
                label,
                directory,
                &CleanupError::Read {
                    path: directory.to_path_buf(),
                    source,
                },
            );
            return;
        }
    };
    let mut children = Vec::new();
    loop {
        match entries.next_entry().await {
            Ok(Some(entry)) => {
                let path = entry.path();
                let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                    continue;
                };
                if !is_checkout_name(&name) {
                    continue;
                }
                match entry.file_type().await {
                    Ok(kind) if kind.is_dir() => children.push(path),
                    Ok(_) => {}
                    Err(source) => log_failure(
                        label,
                        &path,
                        &CleanupError::Inspect {
                            path: path.clone(),
                            source,
                        },
                    ),
                }
            }
            Ok(None) => break,
            Err(source) => {
                log_failure(
                    label,
                    directory,
                    &CleanupError::Read {
                        path: directory.to_path_buf(),
                        source,
                    },
                );
                break;
            }
        }
    }
    children.sort();
    let mut failed = false;
    let mut removed_any = false;
    for child in children {
        let measured = match measure(&child).await {
            Ok(bytes) => bytes,
            Err(error) => {
                failed = true;
                log_failure(label, &child, &error);
                continue;
            }
        };
        match remove_child(&child, task, git).await {
            Ok(()) => {
                removed_any = true;
                log_removed(label, &child, measured, RemovalReason::Startup);
            }
            Err(error) => {
                failed = true;
                log_failure(label, &child, &error);
            }
        }
    }
    if let Some(git) = git
        && removed_any
        && let Err(source) = git.worktree_prune().await
    {
        log_failure(
            label,
            directory,
            &CleanupError::Prune {
                repository: directory.to_path_buf(),
                source,
            },
        );
    }
    if !failed {
        remove_empty_directory(directory, label).await;
    }
}

/// Removes `directory` when it holds no entries any more; a directory that is already gone needs nothing.
async fn remove_empty_directory(directory: &Path, label: &str) {
    let mut entries = match tokio::fs::read_dir(directory).await {
        Ok(entries) => entries,
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => return,
        Err(source) => {
            log_failure(
                label,
                directory,
                &CleanupError::Read {
                    path: directory.to_path_buf(),
                    source,
                },
            );
            return;
        }
    };
    match entries.next_entry().await {
        Ok(None) => {}
        Ok(Some(_)) => return,
        Err(source) => {
            log_failure(
                label,
                directory,
                &CleanupError::Read {
                    path: directory.to_path_buf(),
                    source,
                },
            );
            return;
        }
    }
    if let Err(error) = remove_tree(directory).await {
        log_failure(label, directory, &error);
    }
}

/// Removes a task's whole verify directory, including its checkout children and their worktree registrations.
async fn remove_task_directory(
    directory: &Path,
    task: &TaskId,
    git: Option<&Git>,
) -> Result<Option<u64>, CleanupError> {
    let metadata = match tokio::fs::symlink_metadata(directory).await {
        Ok(metadata) => metadata,
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(CleanupError::Inspect {
                path: directory.to_path_buf(),
                source,
            });
        }
    };
    if !metadata.is_dir() {
        return Ok(None);
    }
    let bytes = measure(directory).await?;
    let mut entries = tokio::fs::read_dir(directory)
        .await
        .map_err(|source| CleanupError::Read {
            path: directory.to_path_buf(),
            source,
        })?;
    let mut children = Vec::new();
    loop {
        match entries.next_entry().await {
            Ok(Some(entry)) => {
                let path = entry.path();
                match entry.file_type().await {
                    Ok(kind) if kind.is_dir() => children.push(path),
                    Ok(_) => {}
                    Err(source) => {
                        return Err(CleanupError::Inspect {
                            path: path.clone(),
                            source,
                        });
                    }
                }
            }
            Ok(None) => break,
            Err(source) => {
                return Err(CleanupError::Read {
                    path: directory.to_path_buf(),
                    source,
                });
            }
        }
    }
    children.sort();
    for child in children {
        remove_child(&child, Some(task), git).await?;
    }
    remove_tree(directory).await?;
    if let Some(git) = git
        && let Err(source) = git.worktree_prune().await
    {
        return Err(CleanupError::Prune {
            repository: directory.to_path_buf(),
            source,
        });
    }
    Ok(Some(bytes))
}

/// Removes one checkout child directory, first removing its git worktree registration when the task's repository is
/// known and the child (or its `<task>` checkout inside) is a worktree.
async fn remove_child(child: &Path, task: Option<&TaskId>, git: Option<&Git>) -> Result<(), CleanupError> {
    if let Some(git) = git
        && let Some(worktree) = worktree_in(child, task).await?
    {
        let path = absolute(&worktree)?;
        git.worktree_remove(&path, RemoveMode::Force)
            .await
            .map_err(|source| CleanupError::Worktree { path: worktree, source })?;
    }
    remove_tree(child).await
}

/// The worktree path inside a checkout child: `<child>/<task>` when that is a git worktree, else the child itself when it
/// is one; `None` for a plain directory.
async fn worktree_in(child: &Path, task: Option<&TaskId>) -> Result<Option<PathBuf>, CleanupError> {
    if let Some(task) = task {
        let inner = child.join(task.as_str());
        if has_git_entry(&inner).await? {
            return Ok(Some(inner));
        }
    }
    if has_git_entry(child).await? {
        return Ok(Some(child.to_path_buf()));
    }
    Ok(None)
}

/// Whether `path` has a `.git` entry.
async fn has_git_entry(path: &Path) -> Result<bool, CleanupError> {
    match tokio::fs::symlink_metadata(path.join(".git")).await {
        Ok(_) => Ok(true),
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(CleanupError::Inspect {
            path: path.to_path_buf(),
            source,
        }),
    }
}

/// Whether `name` is the name of a checkout child of `verify/<task>/`: `check-*` or a number.
fn is_checkout_name(name: &str) -> bool {
    name.starts_with("check-") || (!name.is_empty() && name.bytes().all(|byte| byte.is_ascii_digit()))
}

/// The repository checkout for `task` of `repo` when it can be found: the task's worktree, the recorded checkout, or
/// any remaining worktree of the repository. `None` when the repository is unknown.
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
    let file = home.snapshot_checkout_file(repo);
    match tokio::fs::read_to_string(&file).await {
        Ok(text) => match AbsolutePath::from_str(text.trim_end()) {
            Ok(checkout) => match tokio::fs::try_exists(checkout.as_path()).await {
                Ok(true) => return Some(checkout),
                Ok(false) => {}
                Err(source) => log_failure(
                    task.as_str(),
                    checkout.as_path(),
                    &CleanupError::Inspect {
                        path: checkout.as_path().to_path_buf(),
                        source,
                    },
                ),
            },
            Err(source) => log_failure(
                task.as_str(),
                &file,
                &CleanupError::NotAbsolute {
                    path: file.clone(),
                    source,
                },
            ),
        },
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => {}
        Err(source) => log_failure(
            task.as_str(),
            &file,
            &CleanupError::Read {
                path: file.clone(),
                source,
            },
        ),
    }
    first_worktree_in(&home.worktrees_dir().join(repo.as_str()), task).await
}

/// The first worktree of `directory` in name order, skipping entries that are not worktrees.
async fn first_worktree_in(directory: &Path, task: &TaskId) -> Option<AbsolutePath> {
    let mut entries = match tokio::fs::read_dir(directory).await {
        Ok(entries) => entries,
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => return None,
        Err(source) => {
            log_failure(
                task.as_str(),
                directory,
                &CleanupError::Read {
                    path: directory.to_path_buf(),
                    source,
                },
            );
            return None;
        }
    };
    let mut candidates = Vec::new();
    loop {
        match entries.next_entry().await {
            Ok(Some(entry)) => candidates.push(entry.path()),
            Ok(None) => break,
            Err(source) => {
                log_failure(
                    task.as_str(),
                    directory,
                    &CleanupError::Read {
                        path: directory.to_path_buf(),
                        source,
                    },
                );
                break;
            }
        }
    }
    candidates.sort();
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

/// The bytes under `path`, walked on the blocking pool.
async fn measure(path: &Path) -> Result<u64, CleanupError> {
    let owned = path.to_path_buf();
    let measured = tokio::task::spawn_blocking(move || directory_size(&owned))
        .await
        .map_err(|source| CleanupError::MeasureWorker {
            path: path.to_path_buf(),
            source,
        })?;
    measured.map_err(|source| CleanupError::Measure {
        path: path.to_path_buf(),
        source,
    })
}

/// Removes the directory tree at `path`, restoring owner access to read-only directories first.
async fn remove_tree(path: &Path) -> Result<(), CleanupError> {
    verification::remove_verification_tree(path.to_path_buf())
        .await
        .map_err(|source| CleanupError::Remove {
            path: path.to_path_buf(),
            source,
        })
}

/// The absolute form of `path` for git.
fn absolute(path: &Path) -> Result<AbsolutePath, CleanupError> {
    let text = path.to_str().ok_or_else(|| CleanupError::NotUtf8 {
        path: path.to_path_buf(),
    })?;
    AbsolutePath::from_str(text).map_err(|source| CleanupError::NotAbsolute {
        path: path.to_path_buf(),
        source,
    })
}

/// Logs a removed verification checkout or task verify directory.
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

/// Logs a failed removal as a warning: the start or the change of status goes on.
fn log_failure(task: &str, path: &Path, error: &CleanupError) {
    tracing::warn!(
        event = LogEvent::GitCallFailed.as_str(),
        task = %task,
        path = %path.display(),
        error = %error_chain(error),
        "cannot remove the verification checkout"
    );
}
