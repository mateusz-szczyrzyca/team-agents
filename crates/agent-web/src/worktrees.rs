//! The page `/worktrees`: every worktree of the harness on disk and in the state, with its task, branch, times and
//! size. Read-only: nothing here writes into `AGENTS_HOME`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use agent_core::config::RepoName;
use agent_core::ids::{AgentName, TaskId, TeamId};
use agent_core::state::{State, Timestamp};
use agent_core::status::TaskStatus;
use agent_runtime::store::Home;

/// How long a measurement of a worktree is kept before the page measures it again.
pub(crate) const REFRESH_EVERY: Duration = Duration::from_secs(5 * 60);

/// A worktree that the state names: the task that works in it and the team it belongs to.
#[derive(Debug, Clone)]
pub(crate) struct Named {
    /// The team the task belongs to.
    pub(crate) team: TeamId,
    /// The repository the worktree is a checkout of, as the directory `<repo>/<task>` names it.
    pub(crate) repo: RepoName,
    /// The task that works in the worktree.
    pub(crate) task: TaskId,
    /// The agent that runs the task, shown as a link to its page.
    pub(crate) agent: AgentName,
    /// Where the task is now: running tasks are listed first.
    pub(crate) status: TaskStatus,
    /// Whether the task is over, so that its worktree is no longer in use.
    pub(crate) closed: bool,
}

/// What the disk holds of one worktree, measured by [`measure`].
#[derive(Debug, Clone)]
pub(crate) struct Measured {
    /// The bytes the files of the tree take on disk, directories included.
    pub(crate) bytes: u64,
    /// The newest modification time of a file of the tree; `None` for a tree without files.
    pub(crate) last_change: Option<Timestamp>,
    /// The time of the commit at `HEAD`; `None` when the tree has no commit yet.
    pub(crate) last_commit: Option<Timestamp>,
    /// When the measurement was taken; the page shows its age.
    pub(crate) at: Instant,
}

/// One line of the page: a worktree on disk, the task that the state names for it when there is one.
#[derive(Debug, Clone)]
pub(crate) struct Row {
    /// The directory of the worktree.
    pub(crate) path: PathBuf,
    /// The task the state names for the directory; `None` for an orphan.
    pub(crate) named: Option<Named>,
    /// Whether no task of the state names the directory: it is a leftover on disk.
    pub(crate) orphan: bool,
    /// The cached measurement, when the cache has one.
    pub(crate) measured: Option<Measured>,
}

/// The measurements of the worktrees, kept between two page requests. Each directory has one slot; the slot records
/// when its measurement started, so that a measurement is not started again while it is due to be kept.
#[derive(Debug, Default)]
pub(crate) struct SizeCache {
    /// The slots by directory. The lock guards only the map: no measurement runs while it is held.
    slots: Mutex<BTreeMap<PathBuf, Slot>>,
}

/// The cache state of one worktree.
#[derive(Debug, Clone)]
struct Slot {
    /// When the measurement of the directory started.
    started: Instant,
    /// The outcome of the measurement; `None` when it failed, which the page shows as a line.
    measured: Option<Measured>,
}

/// The worktrees the state names, one per task that has one.
pub(crate) fn named(state: &State, home: &Home) -> Vec<Named> {
    let _ = (state, home);
    Vec::new()
}

/// Every directory of the form `worktrees/<repo>/<task>` on disk, sorted by path; an absent `worktrees/` is no
/// worktree.
pub(crate) fn on_disk(home: &Home) -> std::io::Result<Vec<PathBuf>> {
    let _ = home;
    Ok(Vec::new())
}

/// One row per directory on disk, with the named task of the directory when the state has one; a directory no task
/// names is an orphan.
pub(crate) fn rows(named: Vec<Named>, disk: Vec<PathBuf>) -> Vec<Row> {
    let _ = (named, disk);
    Vec::new()
}

/// Sorts the rows of the page: rows of running tasks first, then by the newest activity, newest first.
pub(crate) fn order(rows: &mut [Row]) {
    let _ = rows;
}

/// Measures the tree at `path`: its size on disk, the newest file change and the time of its last commit.
pub(crate) fn measure(path: &Path) -> std::io::Result<Measured> {
    let _ = path;
    Ok(Measured {
        bytes: 0,
        last_change: None,
        last_commit: None,
        at: Instant::now(),
    })
}

impl SizeCache {
    /// Whether the measurement of `path` must be started at `now`: no slot yet, or the slot started
    /// [`REFRESH_EVERY`] or more ago.
    pub(crate) fn needs_measure(&self, path: &Path, now: Instant) -> bool {
        let _ = (path, now);
        true
    }

    /// Records that the measurement of `path` started at `now`.
    pub(crate) fn begin(&self, path: &Path, now: Instant) {
        let _ = (path, now);
    }

    /// Stores the outcome of the measurement of `path`; `None` when it failed.
    pub(crate) fn finish(&self, path: &Path, measured: Option<Measured>) {
        let _ = (path, measured);
    }

    /// The last outcome stored for `path`, if any.
    pub(crate) fn get(&self, path: &Path) -> Option<Measured> {
        let _ = path;
        None
    }
}

#[cfg(test)]
mod tests;
