//! Runtime cgroup v2 tree setup, per-run cgroup creation and teardown, and self-join for `agent sandbox-exec`.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::num::ParseIntError;
use std::path::{Path, PathBuf};
use std::time::Duration;

use agent_core::cgroup::{
    CgroupParseError, Controller, LimitFormatError, OwnCgroup, RunLimits, check_own_cgroup, missing_controllers,
    parse_cgroup_populated, parse_cgroup_procs, parse_memory_oom_kill, parse_pids_max_events, parse_proc_self_cgroup,
    run_cgroup_name,
};
use agent_core::ids::{RunId, TaskId};
use agent_core::log::LogEvent;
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
#[derive(Debug)]
pub enum SetupOutcome {
    /// The cgroup tree is ready and run cgroups can be created under it.
    Applied(CgroupTree),
    /// Limits could not be applied; runs proceed without cgroups.
    NotApplied(SetupError),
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
    /// [`CreateRunError`] if formatting the limits, creating the directory, or writing a limit file fails.
    pub fn create_run(&self, task: &TaskId, run: &RunId) -> Result<RunCgroup, CreateRunError> {
        let files = self.limits.limit_files()?;
        let dir = self.runs_dir.join(run_cgroup_name(task, run));
        fs::create_dir(&dir).map_err(|source| CreateRunError::CreateDir {
            path: dir.clone(),
            source,
        })?;
        for file in files {
            let path = dir.join(file.name);
            if let Err(source) = fs::write(&path, &file.value) {
                // Best-effort cleanup of the half-initialised cgroup directory while returning the write error.
                if let Err(cleanup_err) = fs::remove_dir(&dir) {
                    tracing::warn!(
                        event = LogEvent::RunCgroupFailed.as_str(),
                        path = %dir.display(),
                        error = %cleanup_err,
                        "failed to clean up cgroup after write error"
                    );
                }
                return Err(CreateRunError::WriteLimit { path, source });
            }
        }
        Ok(RunCgroup { dir })
    }
}

/// Handle for one run's cgroup directory (`<base>/runs/<task>-<run>`).
///
/// Consumed by [`Self::finish`] so each run cgroup is torn down at most once.
#[derive(Debug, PartialEq, Eq)]
pub struct RunCgroup {
    /// Directory of this run's cgroup.
    dir: PathBuf,
}

pub use agent_core::cgroup::RunCgroupEvents;

impl RunCgroup {
    /// Path to this run's cgroup directory.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.dir
    }

    /// Reads `memory.events` (`oom_kill`) and `pids.events` (`max`) from this run's cgroup directory.
    #[must_use]
    pub fn read_events(&self) -> RunCgroupEvents {
        RunCgroupEvents {
            oom_kill: read_optional_event(&self.dir.join("memory.events"), parse_memory_oom_kill),
            pids_max: read_optional_event(&self.dir.join("pids.events"), parse_pids_max_events),
        }
    }

    /// Reads event counts, writes `1` to `cgroup.kill`, waits for `populated 0`, and removes the directory.
    ///
    /// Blocks the calling thread in `std::thread::sleep` for up to [`DEFAULT_UNPOPULATED_POLLS`] ×
    /// [`DEFAULT_POLL_INTERVAL`] (2 s) while waiting for processes to exit; async callers must run this via
    /// `tokio::task::spawn_blocking`.
    ///
    /// # Errors
    /// [`FinishRunError`] if killing, waiting for `populated 0`, or removing the directory fails.
    pub fn finish(self) -> Result<RunCgroupEvents, FinishRunError> {
        self.finish_with_fs(&mut RealCgroupFs, DEFAULT_UNPOPULATED_POLLS)
    }

    /// Internal teardown implementation using `ops` for filesystem removal and polling.
    fn finish_with_fs(self, ops: &mut impl CgroupFs, max_polls: usize) -> Result<RunCgroupEvents, FinishRunError> {
        let events = self.read_events();
        let kill_path = self.dir.join("cgroup.kill");
        fs::write(&kill_path, "1\n").map_err(|source| finish_io(&kill_path, "write cgroup.kill", source))?;
        wait_unpopulated(&self.dir, max_polls, ops)?;
        ops.remove_cgroup_dir(&self.dir)
            .map_err(|source| finish_io(&self.dir, "remove cgroup directory", source))?;
        Ok(events)
    }
}

/// Why [`daemon_cgroup_base`] or [`daemon_cgroup_base_from`] failed.
#[derive(Debug, Error)]
pub enum CgroupBaseError {
    /// Reading `/proc/self/cgroup` failed.
    #[error("cannot read {path:?}")]
    Read {
        /// Path being read.
        path: PathBuf,
        /// Underlying OS error.
        #[source]
        source: io::Error,
    },
    /// Parsing `/proc/self/cgroup` failed.
    #[error("invalid cgroup data in {path:?}")]
    Parse {
        /// Path that contained invalid data.
        path: PathBuf,
        /// Parse failure.
        #[source]
        source: CgroupParseError,
    },
    /// The cgroup base path is not a directory.
    #[error("cgroup base {path:?} is not a directory")]
    NotADirectory {
        /// Path that was not a directory.
        path: PathBuf,
    },
    /// The cgroup base has no `cgroup.controllers` file, so it is not a cgroup v2 directory.
    #[error("cgroup base {path:?} is not a cgroup v2 directory: no cgroup.controllers file")]
    MissingControllersFile {
        /// Path of the missing file.
        path: PathBuf,
    },
}

/// Why [`CgroupTree::create_run`] failed.
#[derive(Debug, Error)]
pub enum CreateRunError {
    /// A configured limit value overflowed when formatted.
    #[error(transparent)]
    Format(#[from] LimitFormatError),
    /// Creating the run's cgroup directory failed.
    #[error("cannot create cgroup directory {path:?}")]
    CreateDir {
        /// Run cgroup directory path.
        path: PathBuf,
        /// Underlying OS error.
        #[source]
        source: io::Error,
    },
    /// Writing a limit control file inside the run's cgroup failed.
    #[error("cannot write cgroup limit {path:?}")]
    WriteLimit {
        /// Control file path.
        path: PathBuf,
        /// Underlying OS error.
        #[source]
        source: io::Error,
    },
}

/// Why [`RunCgroup::finish`] or leftover cleanup failed.
#[derive(Debug, Error)]
pub enum FinishRunError {
    /// A filesystem operation on a cgroup file or directory failed.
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
    /// Parsing `cgroup.events` failed.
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

/// Why setting up the daemon's cgroup v2 tree did not succeed.
#[derive(Debug, Error)]
pub enum SetupError {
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
    /// Removing a leftover run cgroup under `<base>/runs/` failed.
    #[error("cannot clean up leftover cgroup {path:?}")]
    CleanupLeftover {
        /// Leftover run cgroup directory.
        path: PathBuf,
        /// Teardown failure.
        #[source]
        source: FinishRunError,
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

/// Why raising `/proc/self/oom_score_adj` did not succeed after joining the cgroup.
#[derive(Debug, Error)]
pub enum OomScoreAdjError {
    /// Reading `oom_score_adj` failed.
    #[error("cannot read {path:?}")]
    Read {
        /// Path to `oom_score_adj`.
        path: PathBuf,
        /// Underlying OS error.
        #[source]
        source: io::Error,
    },
    /// Parsing the current `oom_score_adj` integer failed.
    #[error("invalid oom_score_adj {value:?} in {path:?}")]
    Parse {
        /// Path to `oom_score_adj`.
        path: PathBuf,
        /// Raw text that failed to parse.
        value: String,
        /// Integer parse error.
        #[source]
        source: ParseIntError,
    },
    /// Writing [`RUN_OOM_SCORE_ADJ`] to `oom_score_adj` failed.
    #[error("cannot write {path:?}")]
    Write {
        /// Path to `oom_score_adj`.
        path: PathBuf,
        /// Underlying OS error.
        #[source]
        source: io::Error,
    },
}

/// Outcome of raising `oom_score_adj` to [`RUN_OOM_SCORE_ADJ`] after joining the cgroup.
#[derive(Debug)]
pub enum OomScoreAdjOutcome {
    /// Raised `oom_score_adj` to [`RUN_OOM_SCORE_ADJ`].
    Raised,
    /// `oom_score_adj` was already at least [`RUN_OOM_SCORE_ADJ`].
    AlreadyAtOrAbove(i32),
    /// Reading, parsing, or writing `oom_score_adj` failed; callers should surface this warning to stderr.
    Failed(OomScoreAdjError),
}

/// Resolves the current process's cgroup base directory from `/proc/self/cgroup` under `/sys/fs/cgroup`.
///
/// # Errors
/// [`CgroupBaseError::Read`] or [`CgroupBaseError::Parse`] if `/proc/self/cgroup` cannot be read or parsed.
pub fn daemon_cgroup_base() -> Result<PathBuf, CgroupBaseError> {
    daemon_cgroup_base_from(Path::new("/proc/self/cgroup"), Path::new("/sys/fs/cgroup"))
}

/// Resolves a cgroup base directory from `proc_cgroup` relative to `cgroup_root`.
///
/// # Errors
/// [`CgroupBaseError::Read`] or [`CgroupBaseError::Parse`] if `proc_cgroup` cannot be read or parsed.
pub fn daemon_cgroup_base_from(proc_cgroup: &Path, cgroup_root: &Path) -> Result<PathBuf, CgroupBaseError> {
    let text = fs::read_to_string(proc_cgroup).map_err(|source| CgroupBaseError::Read {
        path: proc_cgroup.to_path_buf(),
        source,
    })?;
    let rel = parse_proc_self_cgroup(&text).map_err(|source| CgroupBaseError::Parse {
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

/// Checks that `base` is a cgroup v2 directory: a directory with a `cgroup.controllers` file.
///
/// # Errors
/// [`CgroupBaseError::NotADirectory`] if `base` is not a directory,
/// [`CgroupBaseError::MissingControllersFile`] if `base/cgroup.controllers` is missing,
/// [`CgroupBaseError::Read`] if the path cannot be inspected.
pub fn validate_cgroup_base(base: &Path) -> Result<(), CgroupBaseError> {
    let read = |path: &Path, source| CgroupBaseError::Read {
        path: path.to_path_buf(),
        source,
    };
    if !fs::metadata(base).map_err(|source| read(base, source))?.is_dir() {
        return Err(CgroupBaseError::NotADirectory {
            path: base.to_path_buf(),
        });
    }
    let controllers = base.join("cgroup.controllers");
    match fs::metadata(&controllers) {
        Ok(meta) if meta.is_file() => Ok(()),
        Err(source) if source.kind() != io::ErrorKind::NotFound => Err(read(&controllers, source)),
        _ => Err(CgroupBaseError::MissingControllersFile { path: controllers }),
    }
}

/// Sets up the daemon's cgroup v2 tree under `base` using production poll bounds.
///
/// While another process is in the base's `cgroup.procs`, and when cleaning up populated leftover run cgroups, this
/// blocks the calling thread in `std::thread::sleep` for up to [`DEFAULT_UNPOPULATED_POLLS`] × [`DEFAULT_POLL_INTERVAL`]
/// (2 s) each; async callers must run this via
/// `tokio::task::spawn_blocking`.
#[must_use]
pub fn setup_tree(base: &Path, self_pid: u32, limits: RunLimits) -> SetupOutcome {
    if limits.is_empty() {
        return SetupOutcome::NotApplied(SetupError::NoLimits);
    }
    setup_tree_for_containment(base, self_pid, limits)
}

/// Sets up a cgroup v2 tree for containment when `limits` may be empty.
///
/// Unlike [`setup_tree`], empty limits are accepted: the tree still isolates each run in its own cgroup, without
/// writing limit files, so all descendants can be killed when a run ends.
#[must_use]
pub fn setup_tree_for_containment(base: &Path, self_pid: u32, limits: RunLimits) -> SetupOutcome {
    setup_tree_with_fs(base, self_pid, limits, DEFAULT_UNPOPULATED_POLLS, &mut RealCgroupFs)
}

/// Moves the calling process into `cgroup_dir` and raises `/proc/self/oom_score_adj` to [`RUN_OOM_SCORE_ADJ`].
///
/// # Errors
/// [`CgroupJoinError::WriteProcs`] if writing `0` to `<cgroup_dir>/cgroup.procs` fails.
pub fn join_self(cgroup_dir: &Path) -> Result<OomScoreAdjOutcome, CgroupJoinError> {
    join_self_with_oom_path(cgroup_dir, Path::new("/proc/self/oom_score_adj"))
}

/// Like [`join_self`], using `oom_score_adj_path` instead of `/proc/self/oom_score_adj`.
///
/// # Errors
/// [`CgroupJoinError::WriteProcs`] if writing `0` to `<cgroup_dir>/cgroup.procs` fails.
pub fn join_self_with_oom_path(
    cgroup_dir: &Path,
    oom_score_adj_path: &Path,
) -> Result<OomScoreAdjOutcome, CgroupJoinError> {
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
    Ok(raise_oom_score_adj(oom_score_adj_path))
}

/// Low-level cgroupfs operations injected for deterministic fake-tree testing without test-only production paths.
trait CgroupFs {
    /// Creates a child cgroup directory if it does not already exist.
    fn create_cgroup_dir(&mut self, dir: &Path) -> io::Result<()>;
    /// Writes one PID to `procs_path` in a single write call.
    fn write_pid(&mut self, procs_path: &Path, pid: u32) -> io::Result<()>;
    /// Removes an empty cgroup directory.
    fn remove_cgroup_dir(&mut self, dir: &Path) -> io::Result<()>;
    /// Waits between `cgroup.events` polls while waiting for `populated 0`.
    fn on_poll(&mut self, dir: &Path, attempt: usize);
}

/// Production [`CgroupFs`] implementation backed directly by Linux cgroupfs.
struct RealCgroupFs;

impl CgroupFs for RealCgroupFs {
    fn create_cgroup_dir(&mut self, dir: &Path) -> io::Result<()> {
        match fs::create_dir(dir) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => Ok(()),
            Err(err) => Err(err),
        }
    }

    fn write_pid(&mut self, procs_path: &Path, pid: u32) -> io::Result<()> {
        let mut file = OpenOptions::new().write(true).open(procs_path)?;
        write_pid_line(&mut file, pid)
    }

    fn remove_cgroup_dir(&mut self, dir: &Path) -> io::Result<()> {
        fs::remove_dir(dir)
    }

    fn on_poll(&mut self, _dir: &Path, _attempt: usize) {
        std::thread::sleep(DEFAULT_POLL_INTERVAL);
    }
}

/// Writes `pid` followed by a newline in a single [`Write::write_all`] call so Linux cgroupfs never
/// sees a standalone `"\n"` write (which `cgroup_procs_write` rejects with `EINVAL`).
fn write_pid_line(writer: &mut impl Write, pid: u32) -> io::Result<()> {
    let line = format!("{pid}\n");
    writer.write_all(line.as_bytes())?;
    writer.flush()
}

/// Internal entry point for [`setup_tree`] with injected [`CgroupFs`].
fn setup_tree_with_fs(
    base: &Path,
    self_pid: u32,
    limits: RunLimits,
    max_polls: usize,
    ops: &mut impl CgroupFs,
) -> SetupOutcome {
    match try_setup_tree(base, self_pid, limits, max_polls, ops) {
        Ok(tree) => SetupOutcome::Applied(tree),
        Err(err) => SetupOutcome::NotApplied(err),
    }
}

/// Inner fallible implementation of [`setup_tree_with_fs`].
fn try_setup_tree(
    base: &Path,
    self_pid: u32,
    limits: RunLimits,
    max_polls: usize,
    ops: &mut impl CgroupFs,
) -> Result<CgroupTree, SetupError> {
    let pids = read_owned_procs(base, self_pid, max_polls, ops)?;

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
    ops.create_cgroup_dir(&daemon_dir)
        .map_err(|source| SetupError::CreateDir {
            path: daemon_dir.clone(),
            source,
        })?;
    move_pids(&daemon_dir.join("cgroup.procs"), &pids, ops)?;

    let enable = Controller::enable_line(&needed);
    let base_sub = base.join("cgroup.subtree_control");
    fs::write(&base_sub, &enable).map_err(|source| SetupError::Write { path: base_sub, source })?;

    let runs_dir = base.join("runs");
    ops.create_cgroup_dir(&runs_dir)
        .map_err(|source| SetupError::CreateDir {
            path: runs_dir.clone(),
            source,
        })?;
    let runs_sub = runs_dir.join("cgroup.subtree_control");
    fs::write(&runs_sub, &enable).map_err(|source| SetupError::Write { path: runs_sub, source })?;

    cleanup_leftovers(&runs_dir, max_polls, ops)?;
    Ok(CgroupTree {
        base: base.to_path_buf(),
        runs_dir,
        limits,
    })
}

/// Reads `<base>/cgroup.procs` until only the daemon and PID 1 are in it, polling up to `max_polls` times.
///
/// A short-lived process in the base — a `podman exec` into the daemon's container — must not cost the daemon its run
/// limits until the next restart (#1277); a cgroup that stays shared through every poll is refused as before.
fn read_owned_procs(
    base: &Path,
    self_pid: u32,
    max_polls: usize,
    ops: &mut impl CgroupFs,
) -> Result<Vec<u32>, SetupError> {
    let procs_path = base.join("cgroup.procs");
    let mut attempt = 0;
    loop {
        let procs_text = fs::read_to_string(&procs_path).map_err(|source| SetupError::Read {
            path: procs_path.clone(),
            source,
        })?;
        let pids = parse_cgroup_procs(&procs_text).map_err(|source| SetupError::ParseProcs {
            path: procs_path.clone(),
            source,
        })?;
        match check_own_cgroup(&pids, self_pid) {
            OwnCgroup::Owned => return Ok(pids),
            OwnCgroup::Shared { other_count } if attempt >= max_polls => {
                return Err(SetupError::Shared { other_count });
            }
            OwnCgroup::Shared { .. } => {
                attempt += 1;
                ops.on_poll(base, attempt);
            }
        }
    }
}

/// Moves `pids` into `daemon_procs`, ignoring `ESRCH` for processes that exited mid-move.
fn move_pids(daemon_procs: &Path, pids: &[u32], ops: &mut impl CgroupFs) -> Result<(), SetupError> {
    let esrch = rustix::io::Errno::SRCH.raw_os_error();
    for &pid in pids {
        if let Err(source) = ops.write_pid(daemon_procs, pid)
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
fn cleanup_leftovers(runs_dir: &Path, max_polls: usize, ops: &mut impl CgroupFs) -> Result<(), SetupError> {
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
        remove_leftover_run(&dir, max_polls, ops)
            .map_err(|source| SetupError::CleanupLeftover { path: dir, source })?;
    }
    Ok(())
}

/// Kills `dir` if its `cgroup.events` reports `populated 1`, waits for `populated 0`, and removes it.
fn remove_leftover_run(dir: &Path, max_polls: usize, ops: &mut impl CgroupFs) -> Result<(), FinishRunError> {
    let events_path = dir.join("cgroup.events");
    let populated = match fs::read_to_string(&events_path) {
        Ok(text) => parse_cgroup_populated(&text).map_err(|source| FinishRunError::Parse {
            path: events_path.clone(),
            source,
        })?,
        Err(err) if err.kind() == io::ErrorKind::NotFound => false,
        Err(source) => return Err(finish_io(&events_path, "read", source)),
    };
    if populated {
        let kill_path = dir.join("cgroup.kill");
        fs::write(&kill_path, "1\n").map_err(|source| finish_io(&kill_path, "write cgroup.kill", source))?;
        wait_unpopulated(dir, max_polls, ops)?;
    }
    ops.remove_cgroup_dir(dir)
        .map_err(|source| finish_io(dir, "remove leftover cgroup", source))
}

/// Polls `<dir>/cgroup.events` until `populated 0`, invoking `ops.on_poll` up to `max_polls` times.
fn wait_unpopulated(dir: &Path, max_polls: usize, ops: &mut impl CgroupFs) -> Result<(), FinishRunError> {
    let events_path = dir.join("cgroup.events");
    for attempt in 0..=max_polls {
        let text = fs::read_to_string(&events_path).map_err(|source| finish_io(&events_path, "read", source))?;
        let populated = parse_cgroup_populated(&text).map_err(|source| FinishRunError::Parse {
            path: events_path.clone(),
            source,
        })?;
        if !populated {
            return Ok(());
        }
        if attempt == max_polls {
            return Err(FinishRunError::StillPopulated {
                dir: dir.to_path_buf(),
                attempts: max_polls,
            });
        }
        ops.on_poll(dir, attempt + 1);
    }
    Err(FinishRunError::StillPopulated {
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
            tracing::warn!(
                event = LogEvent::RunCgroupFailed.as_str(),
                path = %path.display(),
                error = %err,
                "cannot read cgroup events file"
            );
            return None;
        }
    };
    match parse(&text) {
        Ok(count) => Some(count),
        Err(err) => {
            tracing::warn!(
                event = LogEvent::RunCgroupFailed.as_str(),
                path = %path.display(),
                error = %err,
                "cannot parse cgroup events file"
            );
            None
        }
    }
}

/// Raises `path` (`oom_score_adj`) to [`RUN_OOM_SCORE_ADJ`] when lower, returning a typed outcome.
fn raise_oom_score_adj(path: &Path) -> OomScoreAdjOutcome {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(source) => {
            return OomScoreAdjOutcome::Failed(OomScoreAdjError::Read {
                path: path.to_path_buf(),
                source,
            });
        }
    };
    let trimmed = text.trim();
    let current = match trimmed.parse::<i32>() {
        Ok(value) => value,
        Err(source) => {
            return OomScoreAdjOutcome::Failed(OomScoreAdjError::Parse {
                path: path.to_path_buf(),
                value: trimmed.to_owned(),
                source,
            });
        }
    };
    if current >= RUN_OOM_SCORE_ADJ {
        return OomScoreAdjOutcome::AlreadyAtOrAbove(current);
    }
    let line = format!("{RUN_OOM_SCORE_ADJ}\n");
    match fs::write(path, line.as_bytes()) {
        Ok(()) => OomScoreAdjOutcome::Raised,
        Err(source) => OomScoreAdjOutcome::Failed(OomScoreAdjError::Write {
            path: path.to_path_buf(),
            source,
        }),
    }
}

/// Builds a [`FinishRunError::Io`].
fn finish_io(path: &Path, operation: &'static str, source: io::Error) -> FinishRunError {
    FinishRunError::Io {
        path: path.to_path_buf(),
        operation,
        source,
    }
}
