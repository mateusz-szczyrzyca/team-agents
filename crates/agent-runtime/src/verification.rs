//! Detached, disposable verification of a pinned commit.

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use agent_core::config::{AbsolutePath, EnvName, InvalidValue, Program, Verify};
use agent_core::sandbox::{VerificationPlaces, verification_rules};
use agent_core::state::CommitId;
use tokio::io::AsyncWriteExt as _;

use crate::cli_socket::ensure_private_root;
use crate::git::{CommitIdentity, Git, GitError, RemoveMode};
use crate::process::ProcessSpec;
use crate::sandbox::{KernelSupport, RulesError, SandboxPlan, SandboxRules, SandboxUnavailableError, decide};

/// Internal wrapper transcript destination, removed before executing verified code.
pub const VERIFY_DIAGNOSTICS: &str = "AGENT_VERIFY_DIAGNOSTICS";

/// Mode bits the daemon needs on a directory to list it and remove what it holds.
const OWNER_ACCESS: u32 = 0o700;
/// Prefix of the verification temporary directory: short enough that a nested run's private directory under `/tmp/tam`
/// still leaves the 64-byte reserve of the 107-byte socket path limit.
const VERIFICATION_TEMP_PREFIX: &str = "agent-verify-";

/// Inputs resolved by the daemon before checking a commit.
#[derive(Debug)]
pub struct VerificationRequest {
    /// Unique verification directory below `AGENTS_HOME/verify/<task>`.
    pub directory: AbsolutePath,
    /// Repository from which to create a detached worktree.
    pub source: AbsolutePath,
    /// Exact commit to judge, never a later HEAD.
    pub head: CommitId,
    /// Sandbox and retained build cache configuration.
    pub policy: Verify,
    /// Machine test lock, resolved once at daemon startup.
    pub test_lock: AbsolutePath,
    /// Daemon temporary filesystem, separate from `AGENTS_HOME`.
    pub temporary_root: AbsolutePath,
    /// Probed kernel support, injected so refusal is deterministic.
    pub support: KernelSupport,
}

/// Failure preparing, executing or removing a verification checkout.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum VerificationError {
    /// Portable verification rules could not be serialized.
    #[error("cannot encode verification sandbox rules")]
    Encode {
        /// JSON encoder failure.
        source: serde_json::Error,
    },
    /// Portable rules did not satisfy runtime sandbox validation.
    #[error("invalid verification sandbox rules")]
    Rules {
        /// Rules parser failure.
        source: RulesError,
    },
    /// The kernel cannot enforce mandatory verification isolation.
    #[error("sandbox_unavailable: verification requires Landlock; set [verify] sandbox = false to opt out")]
    SandboxUnavailable {
        /// Kernel capability that is missing.
        source: SandboxUnavailableError,
    },
    /// A verification path or environment name could not be represented.
    #[error("invalid verification value")]
    Value {
        /// Validation failure with the offending value.
        source: InvalidValue,
    },
    /// A filesystem path is not representable in the command environment.
    #[error("verification path is not UTF-8: {path:?}")]
    Encoding {
        /// Unrepresentable path.
        path: PathBuf,
    },
    /// A verification path has no parent for its task's retained cache.
    #[error("verification directory has no parent: {path:?}")]
    Parent {
        /// Invalid verification root.
        path: PathBuf,
    },
    /// The freshly created verification checkout's protected identity could not be recorded.
    #[error("cannot record verification checkout identity")]
    Identity {
        /// Identity capture failure.
        source: crate::git::identity::IdentityError,
    },
    /// Git could not create or remove the detached checkout.
    #[error("cannot {operation} verification checkout")]
    Git {
        /// Failed worktree operation.
        operation: &'static str,
        /// Git's failure, preserved for the reporter.
        source: GitError,
    },
    /// The temporary-directory worker could not be joined.
    #[error("cannot join verification temporary-directory worker")]
    Worker {
        /// Runtime task failure.
        source: tokio::task::JoinError,
    },
    /// A filesystem operation failed at the named verification place.
    #[error("cannot {operation} verification path {path:?}")]
    Io {
        /// Failed filesystem operation.
        operation: &'static str,
        /// File or directory involved.
        path: PathBuf,
        /// Operating system failure.
        source: std::io::Error,
    },
}

/// Owned verification workspace, closed after the entire command group has ended.
#[derive(Debug)]
pub struct VerificationCheckout {
    /// Disposable verification root.
    directory: AbsolutePath,
    /// Detached source checkout below the disposable root.
    checkout: AbsolutePath,
    /// Repository that owns the detached worktree registration.
    git: Git,
    /// Independent temporary filesystem directory.
    temporary: AbsolutePath,
    /// Task cache destination when the human enabled retention, or the shared warm build directory of the task.
    retained: Option<PathBuf>,
    /// Whether `retained` is a shared warm build directory of the task rather than the gate's `kept` directory.
    warm: bool,
    /// Daemon-written sandbox rules, absent only on an explicit human opt-out.
    sandbox: Option<(AbsolutePath, SandboxPlan)>,
    /// Machine test lock path included in verification sandbox rules.
    test_lock: AbsolutePath,
    /// Whether this checkout was prepared with a bound source handle and recorded identity.
    recorded_identity: bool,
}

impl VerificationCheckout {
    /// Creates a fresh workspace for precisely the requested commit, using `source_git` for worktree registration and
    /// recording the new checkout's protected identity under `home`.
    ///
    /// # Errors
    /// Returns [`VerificationError`] if its workspace cannot be prepared or its identity cannot be recorded.
    pub async fn prepare_with_git(
        request: VerificationRequest,
        source_git: Git,
        home: &crate::store::Home,
    ) -> Result<Self, VerificationError> {
        Self::prepare_inner(request, source_git, Some(home), None).await
    }

    /// Creates a fresh workspace for precisely the requested commit whose build directory is the shared warm one at
    /// `warm`, kept by the daemon between the checks of a task.
    ///
    /// The build directory at `warm` is moved into this checkout's `build` while the checkout exists and moved back
    /// at [`Self::close`]. When it is absent (the first check of the task, or another checkout of the task holds it
    /// now), the build starts empty. Its contents are untrusted, as for `kept`. An earlier commit's build can leave
    /// files that a later check uses: the gate judges the commit on a fresh build unless `keep_target` says otherwise.
    /// A check that runs past its limit leaves its partial build warm, so the next check of the task continues it.
    /// Nothing deletes the warm directory while the task lives; it holds one build per task.
    ///
    /// # Errors
    /// Returns [`VerificationError`] if its workspace cannot be prepared or its identity cannot be recorded.
    pub async fn prepare_with_git_warm(
        request: VerificationRequest,
        source_git: Git,
        home: &crate::store::Home,
        warm: AbsolutePath,
    ) -> Result<Self, VerificationError> {
        Self::prepare_inner(request, source_git, Some(home), Some(warm)).await
    }

    /// Creates a fresh workspace for precisely the requested commit.
    ///
    /// # Errors
    /// Returns [`VerificationError`] if its workspace cannot be prepared.
    pub async fn prepare(request: VerificationRequest) -> Result<Self, VerificationError> {
        let source_git = Git::new(
            request.source.clone(),
            CommitIdentity::new("Verification".into(), "verification@example.com".into(), None),
        );
        Self::prepare_inner(request, source_git, None, None).await
    }

    /// Shared workspace creation for standalone and bound-Git daemon verification.
    async fn prepare_inner(
        request: VerificationRequest,
        git: Git,
        home: Option<&crate::store::Home>,
        warm: Option<AbsolutePath>,
    ) -> Result<Self, VerificationError> {
        let plan = if request.policy.sandbox() {
            let json = rules_json(&request.directory, &request.temporary_root, &request.test_lock, &[])?;
            let rules = SandboxRules::parse(&json).map_err(|source| VerificationError::Rules { source })?;
            Some(decide(&rules, request.support).map_err(|source| VerificationError::SandboxUnavailable { source })?)
        } else {
            None
        };
        let parent = request
            .directory
            .as_path()
            .parent()
            .ok_or_else(|| VerificationError::Parent {
                path: request.directory.as_path().to_owned(),
            })?;
        // The checkout carries its task's name, so the working directory of a gate tells which task it judges.
        let task = parent
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| VerificationError::Parent {
                path: request.directory.as_path().to_owned(),
            })?;
        let checkout = absolute(&request.directory.as_path().join(task))?;
        create_directory(parent).await?;
        tokio::fs::create_dir(request.directory.as_path())
            .await
            .map_err(|source| io("create", request.directory.as_path(), source))?;
        let temporary_root = request.temporary_root;
        let temporary = tokio::task::spawn_blocking(move || {
            tempfile::Builder::new()
                .prefix(VERIFICATION_TEMP_PREFIX)
                .tempdir_in(temporary_root.as_path())
                .map(tempfile::TempDir::keep)
                .map_err(|source| io("create temporary directory in", temporary_root.as_path(), source))
        })
        .await
        .map_err(|source| VerificationError::Worker { source });
        let temporary = match temporary.and_then(std::convert::identity) {
            Ok(path) => absolute(&path)?,
            Err(error) => {
                if let Err(error) = remove_directory(request.directory.as_path()).await {
                    // Preparation is already failing; retain its cause and report cleanup separately.
                    tracing::warn!(%error, "cannot remove failed verification directory");
                }
                return Err(error);
            }
        };
        if let Err(source) = git.worktree_add_detached(&checkout, &request.head).await {
            cleanup_directories(&request.directory, &temporary).await;
            return Err(VerificationError::Git {
                operation: "create",
                source,
            });
        }
        // A warm build directory wins over `keep_target`: the checks of a task never touch the gate's `kept`.
        let warm_directory = warm.is_some();
        let retained = match warm {
            Some(warm) => Some(warm.as_path().to_owned()),
            None => request.policy.keep_target().then(|| parent.join("kept")),
        };
        let sandbox = plan
            .map(|plan| absolute(&request.directory.as_path().join("sandbox-rules.json")).map(|path| (path, plan)))
            .transpose()?;
        let workspace = Self {
            directory: request.directory,
            checkout,
            git,
            temporary,
            retained,
            warm: warm_directory,
            sandbox,
            test_lock: request.test_lock.clone(),
            recorded_identity: home.is_some(),
        };
        let initialized = async {
            if let Some(home) = home {
                let home = home.clone();
                let checkout_path = workspace.checkout.as_path().to_owned();
                tokio::task::spawn_blocking(move || crate::git::identity::capture(&home, &checkout_path))
                    .await
                    .map_err(|source| VerificationError::Worker { source })?
                    .map_err(|source| VerificationError::Identity { source })?;
            }
            workspace.prepare_caches().await?;
            workspace.prepare_sandbox(&request.test_lock).await
        }
        .await;
        if let Err(error) = initialized {
            if let Err(cleanup) = workspace.close().await {
                // The initialization failure is the primary error.
                tracing::warn!(%cleanup, "cannot clean failed verification checkout");
            }
            return Err(error);
        }
        Ok(workspace)
    }

    async fn prepare_caches(&self) -> Result<(), VerificationError> {
        for name in ["go-cache", "go-path", "xdg-cache"] {
            create_directory(&self.directory.as_path().join(name)).await?;
        }
        let build = self.directory.as_path().join("build");
        if let Some(retained) = &self.retained {
            match tokio::fs::rename(retained, &build).await {
                // Retained contents are untrusted; only the confined command may traverse them.
                Ok(()) => return Ok(()),
                // A task's first verification has no retained build directory.
                Err(source) if source.kind() == std::io::ErrorKind::NotFound => {}
                Err(source) => return Err(io("restore retained build directory", retained, source)),
            }
        }
        for name in ["target", "cargo-home"] {
            create_directory(&build.join(name)).await?;
        }
        Ok(())
    }

    async fn prepare_sandbox(&self, lock: &AbsolutePath) -> Result<(), VerificationError> {
        let Some((rules_file, _plan)) = &self.sandbox else {
            return Ok(());
        };
        let [file, queue, progress] = lock_paths(lock)?;
        create_directory(queue.as_path()).await?;
        for path in [file.as_path(), progress.as_path()] {
            tokio::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .await
                .map_err(|source| io("open machine lock", path, source))?;
        }
        let json = rules_json(&self.directory, &self.temporary, lock, &[])?;
        // The rules grant the shared root of the socket directories (item 7.1); a run cannot create it itself.
        let socket_root = agent_core::sandbox::cli_socket_root();
        ensure_private_root(&socket_root, self.directory.as_path())
            .await
            .map_err(|source| io("create the CLI socket root", &socket_root, source))?;
        tokio::fs::write(rules_file.as_path(), json)
            .await
            .map_err(|source| io("write sandbox rules", rules_file.as_path(), source))
    }

    fn environment_paths(&self) -> [(&'static str, PathBuf); 7] {
        let root = self.directory.as_path();
        [
            ("CARGO_TARGET_DIR", root.join("build/target")),
            ("CARGO_HOME", root.join("build/cargo-home")),
            ("GOCACHE", root.join("go-cache")),
            ("GOPATH", root.join("go-path")),
            ("XDG_CACHE_HOME", root.join("xdg-cache")),
            ("TMPDIR", self.temporary.as_path().to_owned()),
            // SQLite falls back to /var/tmp without this, which the sandbox refuses.
            ("SQLITE_TMPDIR", self.temporary.as_path().to_owned()),
        ]
    }

    /// Source tree in which verification runs.
    #[must_use]
    pub const fn checkout(&self) -> &AbsolutePath {
        &self.checkout
    }

    /// Disposable root, including the source checkout and build caches.
    #[must_use]
    pub const fn directory(&self) -> &AbsolutePath {
        &self.directory
    }

    /// Independent temporary directory of this checkout, writable by the verified command.
    #[must_use]
    pub const fn temporary(&self) -> &AbsolutePath {
        &self.temporary
    }

    /// Kernel protections the wrapper must report before executing the command.
    #[must_use]
    pub fn sandbox_plan(&self) -> Option<&SandboxPlan> {
        self.sandbox.as_ref().map(|(_path, plan)| plan)
    }

    /// Applies verification directories and the sandbox wrapper to a command.
    ///
    /// # Errors
    /// Returns [`VerificationError`] if a path or sandbox specification is invalid.
    pub fn process_spec(
        &self,
        spec: ProcessSpec,
        agent_binary_dir: &AbsolutePath,
    ) -> Result<ProcessSpec, VerificationError> {
        self.build_process_spec(spec, agent_binary_dir, None)
    }

    fn build_process_spec(
        &self,
        mut spec: ProcessSpec,
        agent_binary_dir: &AbsolutePath,
        rules_override: Option<&Path>,
    ) -> Result<ProcessSpec, VerificationError> {
        spec.working_dir = self.checkout.clone();
        for (name, path) in self.environment_paths() {
            let name = EnvName::from_str(name).map_err(|source| VerificationError::Value { source })?;
            spec.env.insert(name, path_text(&path)?.to_owned());
        }
        if let Some((rules, _plan)) = &self.sandbox {
            let rules_path = rules_override.unwrap_or_else(|| rules.as_path());
            let mut args = vec![
                "sandbox-exec".to_owned(),
                "--rules".to_owned(),
                path_text(rules_path)?.to_owned(),
                "--".to_owned(),
                path_text(spec.program.as_path())?.to_owned(),
            ];
            args.extend(spec.args);
            let program = agent_binary_dir.as_path().join("agent");
            spec.program =
                Program::from_str(path_text(&program)?).map_err(|source| VerificationError::Value { source })?;
            spec.args = args;
        }
        Ok(spec)
    }

    /// Applies verification directories and the sandbox wrapper, adding `devices` as writable paths in a daemon-owned
    /// per-check rules file outside the verification root when sandboxed and `devices` is non-empty.
    ///
    /// # Errors
    /// Returns [`VerificationError`] if the derived rules file cannot be created or a path is invalid.
    pub async fn process_spec_with_devices(
        &self,
        spec: ProcessSpec,
        agent_binary_dir: &AbsolutePath,
        check_name: &str,
        devices: &[PathBuf],
    ) -> Result<ProcessSpec, VerificationError> {
        if devices.is_empty() || self.sandbox.is_none() {
            return self.build_process_spec(spec, agent_binary_dir, None);
        }
        let json = rules_json(&self.directory, &self.temporary, &self.test_lock, devices)?;
        let rules_dir = self.device_rules_dir();
        create_directory(&rules_dir).await?;
        let rules_path = rules_dir.join(format!("sandbox-rules-{check_name}.json"));
        let mut file = tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&rules_path)
            .await
            .map_err(|source| io("create device sandbox rules", &rules_path, source))?;
        file.write_all(json.as_bytes())
            .await
            .map_err(|source| io("write device sandbox rules", &rules_path, source))?;
        file.flush()
            .await
            .map_err(|source| io("flush device sandbox rules", &rules_path, source))?;
        self.build_process_spec(spec, agent_binary_dir, Some(&rules_path))
    }

    /// Daemon-owned sibling directory for per-check device sandbox rules, outside the writable verification root.
    fn device_rules_dir(&self) -> PathBuf {
        let mut path = self.directory.as_path().as_os_str().to_owned();
        path.push(".rules");
        PathBuf::from(path)
    }

    /// Removes the checkout and temporary files, preserving only explicitly retained build artifacts.
    ///
    /// # Errors
    /// Returns [`VerificationError`] if cleanup fails.
    pub async fn close(self) -> Result<(), VerificationError> {
        let mut failure = None;
        if self.retained.is_some()
            && let Err(error) = restore_root_access(self.directory.as_path().to_owned()).await
        {
            record_cleanup(&mut failure, error);
        }
        if let Some(retained) = &self.retained {
            // The warm directory's parent is made only now, so that a refused sandbox creates nothing below `verify`.
            if self.warm
                && let Some(parent) = retained.parent()
                && let Err(error) = create_directory(parent).await
            {
                record_cleanup(&mut failure, error);
            }
            if let Err(source) = tokio::fs::rename(self.directory.as_path().join("build"), retained).await {
                // Another checkout of the task put its build back first: this build is removed with the checkout.
                let held_by_another = self.warm
                    && matches!(
                        source.kind(),
                        std::io::ErrorKind::DirectoryNotEmpty | std::io::ErrorKind::AlreadyExists
                    );
                if !held_by_another {
                    record_cleanup(&mut failure, io("retain build directory", retained, source));
                }
            }
            if self.warm
                && let Err(error) = remove_if_ended(retained).await
            {
                // The task ended while this check held its build: the check that closes last removes it.
                record_cleanup(&mut failure, error);
            }
        }
        for path in [self.directory.as_path(), self.temporary.as_path()] {
            if let Err(error) = restore_owner_access(path.to_owned()).await {
                record_cleanup(&mut failure, error);
            }
        }
        if let Err(source) = self.git.worktree_remove(&self.checkout, RemoveMode::Force).await {
            let dotgit_present = tokio::fs::symlink_metadata(self.checkout.as_path().join(".git"))
                .await
                .is_ok();
            if self.recorded_identity && matches!(source, GitError::Failed { .. }) && dotgit_present {
                // A tampered verification checkout's `.git` fails `git worktree remove` validation; delete the
                // checkout directory and prune its dangling registration through the bound source handle instead.
                if let Err(error) = remove_directory(self.checkout.as_path()).await {
                    record_cleanup(&mut failure, error);
                } else if let Err(prune) = self.git.worktree_prune().await {
                    record_cleanup(
                        &mut failure,
                        VerificationError::Git {
                            operation: "prune",
                            source: prune,
                        },
                    );
                }
            } else {
                record_cleanup(
                    &mut failure,
                    VerificationError::Git {
                        operation: "remove",
                        source,
                    },
                );
            }
        }
        for path in [self.directory.as_path(), self.temporary.as_path()] {
            if let Err(error) = remove_directory(path).await {
                record_cleanup(&mut failure, error);
            }
        }
        if let Err(error) = remove_tree(&self.device_rules_dir()).await {
            record_cleanup(&mut failure, error);
        }
        match failure {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
}

fn lock_paths(lock: &AbsolutePath) -> Result<[AbsolutePath; 3], VerificationError> {
    let mut queue = lock.as_path().as_os_str().to_owned();
    queue.push(".queue");
    let mut progress = lock.as_path().as_os_str().to_owned();
    progress.push(".progress");
    Ok([
        lock.clone(),
        absolute(Path::new(&queue))?,
        absolute(Path::new(&progress))?,
    ])
}

fn rules_json(
    directory: &AbsolutePath,
    temporary: &AbsolutePath,
    lock: &AbsolutePath,
    extra_writable: &[PathBuf],
) -> Result<String, VerificationError> {
    let places = VerificationPlaces {
        directory: directory.clone(),
        temporary: temporary.clone(),
        test_lock: lock_paths(lock)?,
        null_device: absolute(Path::new("/dev/null"))?,
    };
    let mut rules = verification_rules(&places);
    for path in extra_writable {
        rules = rules.with_trusted_writable(absolute(path)?);
    }
    serde_json::to_string(&rules).map_err(|source| VerificationError::Encode { source })
}

fn record_cleanup(failure: &mut Option<VerificationError>, error: VerificationError) {
    if failure.is_some() {
        // Cleanup continues after a failure so other temporary places are not left behind.
        tracing::warn!(%error, "verification cleanup also failed");
    } else {
        *failure = Some(error);
    }
}

async fn cleanup_directories(directory: &AbsolutePath, temporary: &AbsolutePath) {
    for path in [directory.as_path(), temporary.as_path()] {
        if let Err(error) = remove_directory(path).await {
            // A checkout creation error is already being returned to the caller.
            tracing::warn!(%error, "cannot clean failed verification preparation");
        }
    }
}

fn io(operation: &'static str, path: &Path, source: std::io::Error) -> VerificationError {
    VerificationError::Io {
        operation,
        path: path.to_owned(),
        source,
    }
}

fn path_text(path: &Path) -> Result<&str, VerificationError> {
    path.to_str()
        .ok_or_else(|| VerificationError::Encoding { path: path.to_owned() })
}

fn absolute(path: &Path) -> Result<AbsolutePath, VerificationError> {
    AbsolutePath::from_str(path_text(path)?).map_err(|source| VerificationError::Value { source })
}

async fn create_directory(path: &Path) -> Result<(), VerificationError> {
    tokio::fs::create_dir_all(path)
        .await
        .map_err(|source| io("create directory", path, source))
}

/// Gives the daemon back read, write and search on every directory of `root`, so that a tree the verified command left
/// read-only (Go makes its module cache so) can be removed. Symlinks are neither followed nor changed.
///
/// # Errors
/// Returns [`VerificationError`] if a directory cannot be inspected or made writable.
pub async fn restore_owner_access(root: impl AsRef<Path> + Send) -> Result<(), VerificationError> {
    let root = root.as_ref().to_path_buf();
    tokio::task::spawn_blocking(move || {
        let mut pending = vec![root];
        while let Some(directory) = pending.pop() {
            // A directory another caller removed since it was listed has nothing left to restore.
            let Some(metadata) = if_present(std::fs::symlink_metadata(&directory))
                .map_err(|source| io("inspect directory", &directory, source))?
            else {
                continue;
            };
            // A root the command replaced with a link or a file is left for its removal to report.
            if !metadata.is_dir() {
                continue;
            }
            let mut permissions = metadata.permissions();
            if permissions.mode() & OWNER_ACCESS != OWNER_ACCESS {
                permissions.set_mode(permissions.mode() | OWNER_ACCESS);
                // Gone since the inspection above: the next lines find nothing to restore either.
                if_present(std::fs::set_permissions(&directory, permissions))
                    .map_err(|source| io("make removable", &directory, source))?;
            }
            let Some(entries) =
                if_present(std::fs::read_dir(&directory)).map_err(|source| io("list directory", &directory, source))?
            else {
                continue;
            };
            for entry in entries {
                let entry = entry.map_err(|source| io("list directory", &directory, source))?;
                // The type of the entry itself: a symlink to a directory is not one.
                let Some(kind) =
                    if_present(entry.file_type()).map_err(|source| io("inspect entry", &entry.path(), source))?
                else {
                    continue;
                };
                if kind.is_dir() {
                    pending.push(entry.path());
                }
            }
        }
        Ok(())
    })
    .await
    .map_err(|source| VerificationError::Worker { source })?
}

/// Gives the owner search and write access to `root` itself and not to what is in it: moving a build
/// directory out of `root` needs both on `root` before the rest of the tree is restored.
async fn restore_root_access(root: PathBuf) -> Result<(), VerificationError> {
    tokio::task::spawn_blocking(move || {
        let metadata = std::fs::symlink_metadata(&root).map_err(|source| io("inspect directory", &root, source))?;
        if !metadata.is_dir() {
            return Ok(());
        }
        let mut permissions = metadata.permissions();
        if permissions.mode() & OWNER_ACCESS != OWNER_ACCESS {
            permissions.set_mode(permissions.mode() | OWNER_ACCESS);
            std::fs::set_permissions(&root, permissions).map_err(|source| io("make removable", &root, source))?;
        }
        Ok(())
    })
    .await
    .map_err(|source| VerificationError::Worker { source })?
}

async fn remove_directory(path: &Path) -> Result<(), VerificationError> {
    tokio::fs::remove_dir_all(path)
        .await
        .map_err(|source| io("remove directory", path, source))
}

/// Removes the verification directory tree at `path`, giving the owner access to read-only directories first: used for
/// leftover verification checkouts and a task's verify directory.
///
/// # Errors
/// Returns [`VerificationError`] if the directory cannot be inspected, made removable or removed.
pub async fn remove_verification_tree(path: &Path) -> Result<(), VerificationError> {
    remove_directory_tree(path, "inspect verification directory").await
}

/// Removes a task's warm build directory, if it exists: the daemon's removal of a task's build when the task ends.
///
/// # Errors
/// Returns [`VerificationError`] if the directory cannot be inspected, made removable or removed.
pub async fn remove_retained(path: PathBuf) -> Result<(), VerificationError> {
    remove_build_directory(&path).await?;
    remove_marker(&path).await
}

/// Turns a `NotFound` error into `None`: a path that another caller removed meanwhile has nothing left to do.
///
/// # Errors
/// Returns the error unchanged when it is not `NotFound`.
fn if_present<T>(result: std::io::Result<T>) -> std::io::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(source),
    }
}

/// Removes the build directory `path` if it exists, without its ended marker.
///
/// # Errors
/// Returns [`VerificationError`] if the directory cannot be inspected, made removable or removed.
async fn remove_build_directory(path: &Path) -> Result<(), VerificationError> {
    remove_directory_tree(path, "inspect retained build directory").await
}

async fn remove_directory_tree(path: &Path, inspect_operation: &'static str) -> Result<(), VerificationError> {
    match tokio::fs::symlink_metadata(path).await {
        Ok(_) => {}
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(source) => return Err(io(inspect_operation, path, source)),
    }
    // A command may have left read-only directories in the tree: give the owner access before removing it.
    restore_owner_access(path.to_owned()).await?;
    // Another caller may have removed the tree since the inspection above: a tree that is gone is removed.
    remove_tree(path).await
}

/// Removes the tree at `path`; a path that is already gone counts as removed.
///
/// # Errors
/// Returns [`VerificationError`] if the tree exists and cannot be removed.
async fn remove_tree(path: &Path) -> Result<(), VerificationError> {
    if_present(tokio::fs::remove_dir_all(path).await)
        .map(|_| ())
        .map_err(|source| io("remove directory", path, source))
}

/// The marker that says the task of the warm build directory `warm` has ended: `<warm>.ended`, next to it. `None`
/// when `warm` has no UTF-8 file name, which no task directory has, since task ids are ASCII.
fn ended_marker(warm: &Path) -> Option<PathBuf> {
    let name = warm.file_name()?.to_str()?;
    Some(warm.with_file_name(format!("{name}.ended")))
}

/// Removes the ended marker of the warm build directory `warm`, if it exists.
///
/// # Errors
/// Returns [`VerificationError`] if the marker exists but cannot be removed.
async fn remove_marker(warm: &Path) -> Result<(), VerificationError> {
    let Some(marker) = ended_marker(warm) else {
        return Ok(());
    };
    match tokio::fs::remove_file(&marker).await {
        Ok(()) => Ok(()),
        // Never marked, or already cleared: nothing to remove.
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(io("remove ended marker", &marker, source)),
    }
}

/// Removes the warm build directory `warm` when its task has ended, that is when its marker exists.
///
/// # Errors
/// Returns [`VerificationError`] if the marker cannot be inspected or the directory cannot be removed.
async fn remove_if_ended(warm: &Path) -> Result<(), VerificationError> {
    let Some(marker) = ended_marker(warm) else {
        return Ok(());
    };
    let ended = tokio::fs::try_exists(&marker)
        .await
        .map_err(|source| io("inspect ended marker", &marker, source))?;
    if !ended {
        return Ok(());
    }
    remove_build_directory(warm).await
}

#[cfg(test)]
mod tests;

/// Marks the warm build directory `path` as belonging to an ended task and removes it: a check that still holds the
/// build removes it when it closes.
///
/// # Errors
/// Returns [`VerificationError`] if the marker cannot be written or the directory cannot be removed.
pub async fn retire_retained(path: PathBuf) -> Result<(), VerificationError> {
    if let Some(marker) = ended_marker(&path) {
        // The marker is written before the directory goes: a check that closes after this line sees it and removes
        // the build it moved back, and a check that closed before it left a build the removal below takes.
        if let Some(parent) = marker.parent() {
            create_directory(parent).await?;
        }
        tokio::fs::write(&marker, b"")
            .await
            .map_err(|source| io("write ended marker", &marker, source))?;
    }
    remove_build_directory(&path).await
}

/// Clears the ended marker of the warm build directory `path`, when its task is resumed.
///
/// # Errors
/// Returns [`VerificationError`] if the marker cannot be removed.
pub async fn reopen_retained(path: PathBuf) -> Result<(), VerificationError> {
    remove_marker(&path).await
}
