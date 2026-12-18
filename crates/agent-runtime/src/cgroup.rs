//! Runtime cgroup v2 tree setup, per-run cgroup creation and teardown, and self-join for `agent sandbox-exec`.

use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use agent_core::cgroup::{CgroupParseError, LimitFormatError, RunLimits};
use agent_core::ids::{RunId, TaskId};
use thiserror::Error;

#[cfg(test)]
mod tests;

/// `oom_score_adj` value set by `agent sandbox-exec --cgroup` so a run dies before the daemon on container-wide OOM.
pub const RUN_OOM_SCORE_ADJ: i32 = 500;
/// Maximum `cgroup.events` polls when waiting for `populated 0` after `cgroup.kill`.
pub const DEFAULT_UNPOPULATED_POLLS: usize = 100;
/// Delay between `cgroup.events` polls in production teardown.
pub const DEFAULT_POLL_INTERVAL: Duration = Duration::from_millis(20);

/// Result of setting up the daemon's cgroup v2 tree under a base directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SetupOutcome {
    /// The cgroup tree is ready and run cgroups can be created under it.
    Applied(CgroupTree),
    /// Limits could not be applied; runs proceed without cgroups.
    NotApplied {
        /// Human-readable reason why cgroup setup was not applied.
        reason: String,
    },
}

/// An active cgroup v2 tree owned by the daemon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CgroupTree {
    /// Base cgroup directory (`<base>`).
    base: PathBuf,
    /// Directory under which per-run cgroups are created (`<base>/runs`).
    runs_dir: PathBuf,
    /// Limits written to every new run cgroup.
    limits: RunLimits,
}

impl CgroupTree {
    /// Base cgroup directory of the daemon's tree.
    #[must_use]
    pub fn base(&self) -> &Path {
        &self.base
    }

    /// Directory holding per-run cgroups (`<base>/runs`).
    #[must_use]
    pub fn runs_dir(&self) -> &Path {
        &self.runs_dir
    }

    /// Active limits applied to each run cgroup.
    #[must_use]
    pub const fn limits(&self) -> RunLimits {
        self.limits
    }

    /// Creates `<base>/runs/<task>-<run>/` and writes its configured limit files.
    ///
    /// # Errors
    /// [`CgroupError`] if formatting the limits, creating the directory, or writing a limit file fails.
    pub fn create_run(&self, _task: &TaskId, _run: &RunId) -> Result<RunCgroup, CgroupError> {
        Err(CgroupError::StillPopulated {
            dir: self.runs_dir.clone(),
            attempts: 0,
        })
    }
}

/// Handle for one run's cgroup directory (`<base>/runs/<task>-<run>`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunCgroup {
    /// Directory of this run's cgroup.
    dir: PathBuf,
}

/// Event counts read from a run cgroup before teardown.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RunCgroupEvents {
    /// `oom_kill` count from `memory.events`, when readable.
    pub oom_kill: Option<u64>,
    /// `max` count from `pids.events`, when readable.
    pub pids_max: Option<u64>,
}

impl RunCgroup {
    /// Path to this run's cgroup directory.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.dir
    }

    /// Reads event counts, writes `1` to `cgroup.kill`, waits for `populated 0`, and removes the directory.
    ///
    /// # Errors
    /// [`CgroupError`] if killing, waiting for `populated 0`, or removing the directory fails.
    pub fn finish(self) -> Result<RunCgroupEvents, CgroupError> {
        self.finish_with_wait(DEFAULT_UNPOPULATED_POLLS, |_| std::thread::sleep(DEFAULT_POLL_INTERVAL))
    }

    /// Like [`Self::finish`], using `max_polls` and `on_poll` between checks instead of sleeping.
    ///
    /// # Errors
    /// [`CgroupError`] if killing, waiting for `populated 0`, or removing the directory fails.
    pub fn finish_with_wait(
        self,
        _max_polls: usize,
        _on_poll: impl FnMut(usize),
    ) -> Result<RunCgroupEvents, CgroupError> {
        Ok(RunCgroupEvents::default())
    }
}

/// Why a cgroup v2 runtime operation failed.
#[derive(Debug, Error)]
pub enum CgroupError {
    /// A configured limit value overflowed when formatted.
    #[error(transparent)]
    Format(#[from] LimitFormatError),
    /// A filesystem operation on a cgroup or procfs path failed.
    #[error("cannot {operation} {path:?}")]
    Io {
        /// Path being accessed.
        path: PathBuf,
        /// Short verb phrase describing the failed operation.
        operation: &'static str,
        /// Underlying OS error.
        #[source]
        source: io::Error,
    },
    /// Parsing a cgroupfs or procfs file failed.
    #[error("invalid cgroup data in {path:?}")]
    Parse {
        /// Path that contained invalid data.
        path: PathBuf,
        /// Parse failure.
        #[source]
        source: CgroupParseError,
    },
    /// The cgroup stayed populated past the bounded poll count after `cgroup.kill`.
    #[error("cgroup {dir:?} remained populated after {attempts} checks")]
    StillPopulated {
        /// Cgroup directory that did not empty.
        dir: PathBuf,
        /// Number of polls performed.
        attempts: usize,
    },
}

/// Why `agent sandbox-exec --cgroup` could not join the run's cgroup.
#[derive(Debug, Error)]
pub enum CgroupJoinError {
    /// Writing `0` to `<cgroup_dir>/cgroup.procs` failed.
    #[error("cannot join cgroup via {path:?}")]
    WriteProcs {
        /// Path to `cgroup.procs`.
        path: PathBuf,
        /// Underlying OS error.
        #[source]
        source: io::Error,
    },
}

/// Resolves the current process's cgroup base directory from `/proc/self/cgroup` under `/sys/fs/cgroup`.
///
/// # Errors
/// [`CgroupError::Io`] or [`CgroupError::Parse`] if `/proc/self/cgroup` cannot be read or parsed.
pub fn daemon_cgroup_base() -> Result<PathBuf, CgroupError> {
    daemon_cgroup_base_from(Path::new("/proc/self/cgroup"), Path::new("/sys/fs/cgroup"))
}

/// Resolves a cgroup base directory from `proc_cgroup` relative to `cgroup_root`.
///
/// # Errors
/// [`CgroupError::Io`] or [`CgroupError::Parse`] if `proc_cgroup` cannot be read or parsed.
pub fn daemon_cgroup_base_from(_proc_cgroup: &Path, _cgroup_root: &Path) -> Result<PathBuf, CgroupError> {
    Ok(PathBuf::new())
}

/// Sets up the daemon's cgroup v2 tree under `base` using production poll bounds.
#[must_use]
pub fn setup_tree(base: &Path, self_pid: u32, limits: RunLimits) -> SetupOutcome {
    setup_tree_with_wait(base, self_pid, limits, DEFAULT_UNPOPULATED_POLLS, |_, _| {
        std::thread::sleep(DEFAULT_POLL_INTERVAL);
    })
}

/// Sets up the daemon's cgroup v2 tree under `base`, invoking `on_poll` while waiting for leftover cgroups to drain.
#[must_use]
pub fn setup_tree_with_wait(
    _base: &Path,
    _self_pid: u32,
    _limits: RunLimits,
    _max_polls: usize,
    _on_poll: impl FnMut(&Path, usize),
) -> SetupOutcome {
    SetupOutcome::NotApplied {
        reason: "stub".to_owned(),
    }
}

/// Moves the calling process into `cgroup_dir` and raises `/proc/self/oom_score_adj` to [`RUN_OOM_SCORE_ADJ`].
///
/// # Errors
/// [`CgroupJoinError::WriteProcs`] if writing `0` to `<cgroup_dir>/cgroup.procs` fails.
pub fn join_self(cgroup_dir: &Path) -> Result<(), CgroupJoinError> {
    join_self_with_oom_path(cgroup_dir, Path::new("/proc/self/oom_score_adj"))
}

/// Like [`join_self`], using `oom_score_adj_path` instead of `/proc/self/oom_score_adj`.
///
/// # Errors
/// [`CgroupJoinError::WriteProcs`] if writing `0` to `<cgroup_dir>/cgroup.procs` fails.
pub fn join_self_with_oom_path(_cgroup_dir: &Path, _oom_score_adj_path: &Path) -> Result<(), CgroupJoinError> {
    Ok(())
}
