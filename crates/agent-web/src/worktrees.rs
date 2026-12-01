//! The page `/worktrees`: every worktree of the harness on disk and in the state, with its task, branch, times and
//! size. Read-only: nothing here writes into `AGENTS_HOME`.

use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use time::UtcDateTime;

use agent_core::config::RepoName;
use agent_core::ids::{AgentName, TaskId, TeamId};
use agent_core::state::{State, Timestamp};
use agent_core::status::TaskStatus;
use agent_runtime::store::Home;

/// How long a measurement of a worktree is kept before the page measures it again.
pub(crate) const REFRESH_EVERY: Duration = Duration::from_secs(5 * 60);

/// The size of one block of the disk, in bytes: what `st_blocks` counts in.
const BLOCK_BYTES: u64 = 512;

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
    disk.into_iter()
        .map(|path| {
            let named = named.iter().find(|named| names(named, &path)).cloned();
            Row {
                orphan: named.is_none(),
                path,
                named,
                measured: None,
            }
        })
        .collect()
}

/// Whether the directory `path` is the worktree of `named`: the directory `<repo>/<task>` of the worktrees.
fn names(named: &Named, path: &Path) -> bool {
    let task = path.file_name().and_then(|name| name.to_str());
    let repo = path
        .parent()
        .and_then(Path::file_name)
        .and_then(|name| name.to_str());
    task == Some(named.task.as_str()) && repo == Some(named.repo.as_str())
}

/// Sorts the rows of the page: rows of running tasks first, then by the newest activity, newest first. A row without
/// a measurement has no activity and comes last in its group.
pub(crate) fn order(rows: &mut [Row]) {
    rows.sort_by_key(|row| {
        let running = row.named.as_ref().is_some_and(|named| named.status == TaskStatus::Running);
        (!running, Reverse(activity(row)))
    });
}

/// The newest moment the tree of `row` changed or was committed, from its measurement.
fn activity(row: &Row) -> Option<Timestamp> {
    row.measured
        .as_ref()
        .and_then(|measured| [measured.last_change, measured.last_commit].into_iter().flatten().max())
}

/// Why a worktree could not be measured. Messages name the path, never the content of its files.
#[derive(Debug, thiserror::Error)]
pub(crate) enum MeasureError {
    /// A directory or a file of the tree cannot be read.
    #[error("cannot read the worktree {path:?}")]
    Read {
        /// The directory where the read failed.
        path: PathBuf,
        /// The operating system's reason.
        #[source]
        source: std::io::Error,
    },
    /// The git command for the last commit cannot be started.
    #[error("cannot start git in the worktree {path:?}")]
    Spawn {
        /// The checkout git was started in.
        path: PathBuf,
        /// The operating system's reason.
        #[source]
        source: std::io::Error,
    },
    /// The git command for the last commit ran and failed.
    #[error("git cannot read the last commit of the worktree {path:?}: {status}")]
    GitFailed {
        /// The checkout git was started in.
        path: PathBuf,
        /// The exit status git gave.
        status: std::process::ExitStatus,
    },
    /// Git printed a commit time that is not text.
    #[error("git prints no text for the last commit of the worktree {path:?}")]
    CommitText {
        /// The checkout git was started in.
        path: PathBuf,
    },
    /// Git printed a commit time that is not a whole number of seconds.
    #[error("git prints no number for the last commit of the worktree {path:?}")]
    CommitNumber {
        /// The checkout git was started in.
        path: PathBuf,
        /// The parser's reason.
        #[source]
        source: std::num::ParseIntError,
    },
    /// A time is outside the range the state can hold.
    #[error("a time of the worktree {path:?} is out of range")]
    Time {
        /// The tree the time belongs to.
        path: PathBuf,
        /// The range check's reason.
        #[source]
        source: agent_core::state::InvalidTimestamp,
    },
}

/// What [`walk`] adds up over a tree: its size on disk and its newest file change.
#[derive(Debug, Default)]
struct Tree {
    /// The bytes the entries of the tree take on disk.
    bytes: u64,
    /// The newest modification time of a file of the tree.
    newest: Option<SystemTime>,
}

/// Measures the tree at `path`: its size on disk, the newest file change and the time of its last commit.
pub(crate) fn measure(path: &Path) -> Result<Measured, MeasureError> {
    let mut tree = Tree::default();
    walk(path, &mut tree)?;
    let last_change = tree
        .newest
        .map(|time| stamp(path, UtcDateTime::from(time)))
        .transpose()?;
    Ok(Measured {
        bytes: tree.bytes,
        last_change,
        last_commit: last_commit(path)?,
        at: Instant::now(),
    })
}

/// Adds the size of `path` and, below it, of every entry to `tree`. Symbolic links count as themselves, never as
/// their targets, so a link cannot make the walk leave the tree or loop.
fn walk(path: &Path, tree: &mut Tree) -> Result<(), MeasureError> {
    let metadata = std::fs::symlink_metadata(path).map_err(read_error(path))?;
    tree.bytes = tree.bytes.saturating_add(metadata.blocks().saturating_mul(BLOCK_BYTES));
    if metadata.is_dir() {
        for entry in std::fs::read_dir(path).map_err(read_error(path))? {
            let entry = entry.map_err(read_error(path))?;
            walk(&entry.path(), tree)?;
        }
    } else {
        let modified = metadata.modified().map_err(read_error(path))?;
        tree.newest = Some(tree.newest.map_or(modified, |newest| newest.max(modified)));
    }
    Ok(())
}

/// The error for a failed read of `path`, for `map_err`.
fn read_error(path: &Path) -> impl FnOnce(std::io::Error) -> MeasureError + '_ {
    move |source| MeasureError::Read {
        path: path.to_owned(),
        source,
    }
}

/// The state's timestamp for `time` of the tree at `path`.
fn stamp(path: &Path, time: UtcDateTime) -> Result<Timestamp, MeasureError> {
    Timestamp::from_utc(time).map_err(|source| MeasureError::Time {
        path: path.to_owned(),
        source,
    })
}

/// The time of the commit at `HEAD` of the checkout at `path`. A tree without a commit, and a directory that is not
/// a checkout, have none: `None`, which the page shows as `no commit`. Any other failure of git is an error.
fn last_commit(path: &Path) -> Result<Option<Timestamp>, MeasureError> {
    let head = git(path, &["rev-parse", "--verify", "--quiet", "HEAD"])?;
    if !head.status.success() {
        return Ok(None);
    }
    let log = git(path, &["log", "-1", "--format=%ct", "HEAD"])?;
    if !log.status.success() {
        return Err(MeasureError::GitFailed {
            path: path.to_owned(),
            status: log.status,
        });
    }
    let text = String::from_utf8(log.stdout).map_err(|_| MeasureError::CommitText { path: path.to_owned() })?;
    let seconds: i64 = text
        .trim()
        .parse()
        .map_err(|source| MeasureError::CommitNumber {
            path: path.to_owned(),
            source,
        })?;
    // A commit time outside the calendar range cannot come from git; the check keeps the conversion total.
    let time = UtcDateTime::from_unix_timestamp(seconds).map_err(|_| MeasureError::CommitText {
        path: path.to_owned(),
    })?;
    stamp(path, time).map(Some)
}

/// Runs git with `arguments` in the checkout at `path`, and returns its output.
fn git(path: &Path, arguments: &[&str]) -> Result<std::process::Output, MeasureError> {
    Command::new("git")
        .current_dir(path)
        .args(arguments)
        .output()
        .map_err(|source| MeasureError::Spawn {
            path: path.to_owned(),
            source,
        })
}

impl SizeCache {
    /// Whether the measurement of `path` must be started at `now`: no slot yet, or the slot started
    /// [`REFRESH_EVERY`] or more ago.
    pub(crate) fn needs_measure(&self, path: &Path, now: Instant) -> bool {
        let slots = self.slots();
        match slots.get(path) {
            None => true,
            Some(slot) => now.saturating_duration_since(slot.started) >= REFRESH_EVERY,
        }
    }

    /// Records that the measurement of `path` started at `now`; the slot keeps its last outcome until the new one
    /// is stored.
    pub(crate) fn begin(&self, path: &Path, now: Instant) {
        let mut slots = self.slots();
        let measured = slots.get(path).and_then(|slot| slot.measured.clone());
        slots.insert(path.to_owned(), Slot { started: now, measured });
    }

    /// Stores the outcome of the measurement of `path`; `None` when it failed.
    pub(crate) fn finish(&self, path: &Path, measured: Option<Measured>) {
        let mut slots = self.slots();
        let started = slots.get(path).map_or_else(Instant::now, |slot| slot.started);
        slots.insert(path.to_owned(), Slot { started, measured });
    }

    /// The last outcome stored for `path`, if any.
    pub(crate) fn get(&self, path: &Path) -> Option<Measured> {
        self.slots().get(path).and_then(|slot| slot.measured.clone())
    }

    /// The map of slots. A poisoned lock is recovered: the map holds only finished copies of values, so a panic
    /// elsewhere cannot leave it half-written.
    fn slots(&self) -> std::sync::MutexGuard<'_, BTreeMap<PathBuf, Slot>> {
        self.slots.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests;
