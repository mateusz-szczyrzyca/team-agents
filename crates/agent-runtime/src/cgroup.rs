//! Runtime cgroup v2 tree setup, per-run cgroup creation and teardown, and self-join for `agent sandbox-exec`.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use agent_core::cgroup::{
    CgroupParseError, Controller, LimitFormatError, OwnCgroup, RunLimits, check_own_cgroup, missing_controllers,
    parse_cgroup_populated, parse_cgroup_procs, parse_memory_oom_kill, parse_pids_max_events, parse_proc_self_cgroup,
    run_cgroup_name,
};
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
    pub fn create_run(&self, task: &TaskId, run: &RunId) -> Result<RunCgroup, CgroupError> {
        let files = self.limits.limit_files()?;
        let dir = self.runs_dir.join(run_cgroup_name(task, run));
        fs::create_dir(&dir).map_err(|source| io_err(&dir, "create cgroup directory", source))?;
        for file in files {
            let path = dir.join(file.name);
            if let Err(source) = fs::write(&path, &file.value) {
                // Best-effort cleanup of the half-initialised cgroup directory while returning the write error.
                if let Err(cleanup_err) = remove_cgroup_dir(&dir) {
                    tracing::warn!(path = %dir.display(), error = %cleanup_err, "failed to clean up cgroup after write error");
                }
                return Err(io_err(&path, "write cgroup limit", source));
            }
        }
        Ok(RunCgroup { dir })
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
        max_polls: usize,
        on_poll: impl FnMut(usize),
    ) -> Result<RunCgroupEvents, CgroupError> {
        let events = RunCgroupEvents {
            oom_kill: read_optional_event(&self.dir.join("memory.events"), parse_memory_oom_kill),
            pids_max: read_optional_event(&self.dir.join("pids.events"), parse_pids_max_events),
        };
        let kill_path = self.dir.join("cgroup.kill");
        fs::write(&kill_path, "1\n").map_err(|source| io_err(&kill_path, "write cgroup.kill", source))?;
        wait_unpopulated(&self.dir, max_polls, on_poll)?;
        remove_cgroup_dir(&self.dir).map_err(|source| io_err(&self.dir, "remove cgroup directory", source))?;
        Ok(events)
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
pub fn daemon_cgroup_base_from(proc_cgroup: &Path, cgroup_root: &Path) -> Result<PathBuf, CgroupError> {
    let text = fs::read_to_string(proc_cgroup).map_err(|source| io_err(proc_cgroup, "read", source))?;
    let rel = parse_proc_self_cgroup(&text).map_err(|source| CgroupError::Parse {
        path: proc_cgroup.to_path_buf(),
        source,
    })?;
    let trimmed = rel.trim_start_matches('/');
    if trimmed.is_empty() {
        Ok(cgroup_root.to_path_buf())
    } else {
        Ok(cgroup_root.join(trimmed))
    }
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
    base: &Path,
    self_pid: u32,
    limits: RunLimits,
    max_polls: usize,
    on_poll: impl FnMut(&Path, usize),
) -> SetupOutcome {
    match try_setup_tree(base, self_pid, limits, max_polls, on_poll) {
        Ok(tree) => SetupOutcome::Applied(tree),
        Err(err) => SetupOutcome::NotApplied {
            reason: format_error_chain(&err),
        },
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
pub fn join_self_with_oom_path(cgroup_dir: &Path, oom_score_adj_path: &Path) -> Result<(), CgroupJoinError> {
    let procs_path = cgroup_dir.join("cgroup.procs");
    let mut file = OpenOptions::new()
        .write(true)
        .open(&procs_path)
        .map_err(|source| CgroupJoinError::WriteProcs {
            path: procs_path.clone(),
            source,
        })?;
    file.write_all(b"0\n").map_err(|source| CgroupJoinError::WriteProcs {
        path: procs_path.clone(),
        source,
    })?;
    file.flush().map_err(|source| CgroupJoinError::WriteProcs {
        path: procs_path,
        source,
    })?;
    raise_oom_score_adj(oom_score_adj_path);
    Ok(())
}

/// Why setting up the daemon's cgroup v2 tree did not succeed.
#[derive(Debug, Error)]
enum SetupError {
    /// All configured limits are zero.
    #[error("no run limits configured")]
    NoLimits,
    /// Reading a cgroup control file or directory failed.
    #[error("cannot read {path:?}")]
    Read {
        /// Path being read.
        path: PathBuf,
        /// Underlying OS error.
        #[source]
        source: io::Error,
    },
    /// Parsing `<base>/cgroup.procs` failed.
    #[error("invalid {path:?}")]
    ParseProcs {
        /// Path to `cgroup.procs`.
        path: PathBuf,
        /// Parse error.
        #[source]
        source: CgroupParseError,
    },
    /// Other processes share the daemon's cgroup.
    #[error("the daemon shares its cgroup with {other_count} other processes")]
    Shared {
        /// Number of PIDs other than the daemon and PID `1`.
        other_count: usize,
    },
    /// One or more required controllers are missing from `<base>/cgroup.controllers`.
    #[error("missing cgroup controllers: {names}")]
    MissingControllers {
        /// Comma-separated list of missing controller names.
        names: String,
    },
    /// Creating a child cgroup directory (`daemon/` or `runs/`) failed.
    #[error("cannot create {path:?}")]
    CreateDir {
        /// Directory being created.
        path: PathBuf,
        /// Underlying OS error.
        #[source]
        source: io::Error,
    },
    /// Writing a cgroup control file (`cgroup.subtree_control`) failed.
    #[error("cannot write {path:?}")]
    Write {
        /// Control file being written.
        path: PathBuf,
        /// Underlying OS error.
        #[source]
        source: io::Error,
    },
    /// Moving a PID into `<base>/daemon/cgroup.procs` failed.
    #[error("cannot move PID {pid} to {path:?}")]
    MovePid {
        /// PID being moved.
        pid: u32,
        /// Path to `<base>/daemon/cgroup.procs`.
        path: PathBuf,
        /// Underlying OS error.
        #[source]
        source: io::Error,
    },
    /// Inspecting an entry inside `<base>/runs/` failed.
    #[error("cannot inspect {path:?}")]
    InspectEntry {
        /// Entry path being inspected.
        path: PathBuf,
        /// Underlying OS error.
        #[source]
        source: io::Error,
    },
}

/// Formats an error with its full `source()` chain separated by `": "`.
fn format_error_chain(err: &dyn std::error::Error) -> String {
    let mut out = err.to_string();
    let mut current = err.source();
    while let Some(source) = current {
        out.push_str(": ");
        out.push_str(&source.to_string());
        current = source.source();
    }
    out
}

/// Inner fallible implementation of [`setup_tree_with_wait`].
fn try_setup_tree(
    base: &Path,
    self_pid: u32,
    limits: RunLimits,
    max_polls: usize,
    mut on_poll: impl FnMut(&Path, usize),
) -> Result<CgroupTree, SetupError> {
    if limits.is_empty() {
        return Err(SetupError::NoLimits);
    }
    let procs_path = base.join("cgroup.procs");
    let procs_text = fs::read_to_string(&procs_path).map_err(|source| SetupError::Read {
        path: procs_path.clone(),
        source,
    })?;
    let pids = parse_cgroup_procs(&procs_text).map_err(|source| SetupError::ParseProcs {
        path: procs_path,
        source,
    })?;
    match check_own_cgroup(&pids, self_pid) {
        OwnCgroup::Owned => {}
        OwnCgroup::Shared { other_count } => return Err(SetupError::Shared { other_count }),
    }

    let needed = limits.needed_controllers();
    let controllers_path = base.join("cgroup.controllers");
    let available = fs::read_to_string(&controllers_path).map_err(|source| SetupError::Read {
        path: controllers_path,
        source,
    })?;
    let missing = missing_controllers(&available, &needed);
    if !missing.is_empty() {
        let names = missing.iter().map(|c| c.as_str()).collect::<Vec<_>>().join(", ");
        return Err(SetupError::MissingControllers { names });
    }

    let daemon_dir = base.join("daemon");
    create_dir_if_missing(&daemon_dir).map_err(|source| SetupError::CreateDir {
        path: daemon_dir.clone(),
        source,
    })?;
    move_pids(&daemon_dir.join("cgroup.procs"), &pids)?;

    let enable = Controller::enable_line(&needed);
    let base_sub = base.join("cgroup.subtree_control");
    fs::write(&base_sub, &enable).map_err(|source| SetupError::Write { path: base_sub, source })?;

    let runs_dir = base.join("runs");
    create_dir_if_missing(&runs_dir).map_err(|source| SetupError::CreateDir {
        path: runs_dir.clone(),
        source,
    })?;
    let runs_sub = runs_dir.join("cgroup.subtree_control");
    fs::write(&runs_sub, &enable).map_err(|source| SetupError::Write { path: runs_sub, source })?;

    cleanup_leftovers(&runs_dir, max_polls, &mut on_poll)?;
    Ok(CgroupTree {
        base: base.to_path_buf(),
        runs_dir,
        limits,
    })
}

/// Moves `pids` into `daemon_procs`, ignoring `ESRCH` for processes that exited mid-move.
fn move_pids(daemon_procs: &Path, pids: &[u32]) -> Result<(), SetupError> {
    let esrch = rustix::io::Errno::SRCH.raw_os_error();
    for &pid in pids {
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(daemon_procs)
            .map_err(|source| SetupError::MovePid {
                pid,
                path: daemon_procs.to_path_buf(),
                source,
            })?;
        let write_res = writeln!(file, "{pid}").and_then(|()| file.flush());
        if let Err(source) = write_res
            && source.raw_os_error() != Some(esrch)
        {
            return Err(SetupError::MovePid {
                pid,
                path: daemon_procs.to_path_buf(),
                source,
            });
        }
    }
    Ok(())
}

/// Kills any populated leftover run cgroups under `runs_dir` and removes every leftover directory.
fn cleanup_leftovers(
    runs_dir: &Path,
    max_polls: usize,
    on_poll: &mut impl FnMut(&Path, usize),
) -> Result<(), SetupError> {
    let entries = fs::read_dir(runs_dir).map_err(|source| SetupError::Read {
        path: runs_dir.to_path_buf(),
        source,
    })?;
    for entry in entries {
        let entry = entry.map_err(|source| SetupError::Read {
            path: runs_dir.to_path_buf(),
            source,
        })?;
        let dir = entry.path();
        let file_type = entry.file_type().map_err(|source| SetupError::InspectEntry {
            path: dir.clone(),
            source,
        })?;
        if !file_type.is_dir() {
            continue;
        }
        if let Err(err) = remove_leftover_run(&dir, max_polls, |attempt| on_poll(&dir, attempt)) {
            // A stuck leftover from an earlier daemon does not stop new runs from using the tree.
            tracing::warn!(path = %dir.display(), error = %err, "failed to remove leftover run cgroup");
        }
    }
    Ok(())
}

/// Kills `dir` if its `cgroup.events` reports `populated 1`, waits for `populated 0`, and removes it.
fn remove_leftover_run(dir: &Path, max_polls: usize, on_poll: impl FnMut(usize)) -> Result<(), CgroupError> {
    let events_path = dir.join("cgroup.events");
    let populated = match fs::read_to_string(&events_path) {
        Ok(text) => parse_cgroup_populated(&text).map_err(|source| CgroupError::Parse {
            path: events_path.clone(),
            source,
        })?,
        Err(err) if err.kind() == io::ErrorKind::NotFound => false,
        Err(source) => return Err(io_err(&events_path, "read", source)),
    };
    if populated {
        let kill_path = dir.join("cgroup.kill");
        fs::write(&kill_path, "1\n").map_err(|source| io_err(&kill_path, "write cgroup.kill", source))?;
        wait_unpopulated(dir, max_polls, on_poll)?;
    }
    remove_cgroup_dir(dir).map_err(|source| io_err(dir, "remove leftover cgroup", source))
}

/// Polls `<dir>/cgroup.events` until `populated 0`, invoking `on_poll` up to `max_polls` times.
fn wait_unpopulated(dir: &Path, max_polls: usize, mut on_poll: impl FnMut(usize)) -> Result<(), CgroupError> {
    let events_path = dir.join("cgroup.events");
    for attempt in 0..=max_polls {
        let text = fs::read_to_string(&events_path).map_err(|source| io_err(&events_path, "read", source))?;
        let populated = parse_cgroup_populated(&text).map_err(|source| CgroupError::Parse {
            path: events_path.clone(),
            source,
        })?;
        if !populated {
            return Ok(());
        }
        if attempt == max_polls {
            return Err(CgroupError::StillPopulated {
                dir: dir.to_path_buf(),
                attempts: max_polls,
            });
        }
        on_poll(attempt + 1);
    }
    Err(CgroupError::StillPopulated {
        dir: dir.to_path_buf(),
        attempts: max_polls,
    })
}

/// Reads an optional event file (`memory.events`, `pids.events`), logging and returning `None` on error.
fn read_optional_event(path: &Path, parse: fn(&str) -> Result<u64, CgroupParseError>) -> Option<u64> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return None,
        Err(err) => {
            tracing::warn!(path = %path.display(), error = %err, "cannot read cgroup events file");
            return None;
        }
    };
    match parse(&text) {
        Ok(count) => Some(count),
        Err(err) => {
            tracing::warn!(path = %path.display(), error = %err, "cannot parse cgroup events file");
            None
        }
    }
}

/// Raises `oom_score_adj_path` to [`RUN_OOM_SCORE_ADJ`] when lower; logs and continues if unavailable (e.g. Landlock).
fn raise_oom_score_adj(path: &Path) {
    let current = match fs::read_to_string(path) {
        Ok(text) => match text.trim().parse::<i32>() {
            Ok(value) => value,
            Err(err) => {
                tracing::warn!(path = %path.display(), error = %err, "cannot parse oom_score_adj");
                return;
            }
        },
        Err(err) => {
            tracing::warn!(path = %path.display(), error = %err, "cannot read oom_score_adj");
            return;
        }
    };
    if current >= RUN_OOM_SCORE_ADJ {
        return;
    }
    if let Err(err) = fs::write(path, format!("{RUN_OOM_SCORE_ADJ}\n")) {
        // Best-effort preference: restricted environments (e.g. nested Landlock) may deny writes to /proc/self.
        tracing::warn!(path = %path.display(), error = %err, "cannot raise oom_score_adj");
    }
}

/// Creates `dir` if it does not already exist.
fn create_dir_if_missing(dir: &Path) -> io::Result<()> {
    match fs::create_dir(dir) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(err) => Err(err),
    }
}

/// Removes a cgroup directory: direct `rmdir` on real cgroupfs, or unlinks regular files first on a plain filesystem.
fn remove_cgroup_dir(dir: &Path) -> io::Result<()> {
    match fs::remove_dir(dir) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::DirectoryNotEmpty => {
            for entry in fs::read_dir(dir)? {
                let entry = entry?;
                if entry.file_type()?.is_dir() {
                    return Err(err);
                }
                fs::remove_file(entry.path())?;
            }
            fs::remove_dir(dir)
        }
        Err(err) => Err(err),
    }
}

/// Builds a [`CgroupError::Io`].
fn io_err(path: &Path, operation: &'static str, source: io::Error) -> CgroupError {
    CgroupError::Io {
        path: path.to_path_buf(),
        operation,
        source,
    }
}
