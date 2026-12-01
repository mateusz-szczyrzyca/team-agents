//! The page `/worktrees`: every worktree of the harness on disk and in the state, with its task, branch, times and
//! size. Read-only: nothing here writes into `AGENTS_HOME`.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use time::UtcDateTime;

use agent_core::config::RepoName;
use agent_core::ids::{AgentName, TaskId, TeamId};
use agent_core::state::{State, Timestamp};
use agent_core::status::TaskStatus;
use agent_runtime::store::Home;

use crate::closed::settled;
use crate::html::{Html, Markup};
use crate::when::shown;
use agent_core::local_time::Zone;

/// How long a measurement of a worktree is kept before the page measures it again.
pub(crate) const REFRESH_EVERY: Duration = Duration::from_mins(5);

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

impl Slot {
    /// Whether the slot holds a finished measurement that failed.
    fn started_and_failed(&self) -> bool {
        self.measured.is_none() && self.failed
    }
}

/// The cache state of one worktree.
#[derive(Debug, Clone)]
struct Slot {
    /// When the measurement of the directory started.
    started: Instant,
    /// The outcome of the last finished measurement; `None` while none has finished or the last one failed.
    measured: Option<Measured>,
    /// Whether the last finished measurement failed.
    failed: bool,
}

/// The worktrees the state names: one per member and reviewer of every team, in the repository of its team.
pub(crate) fn named(state: &State) -> Vec<Named> {
    let mut named = Vec::new();
    for team in state.teams() {
        for member in team
            .crew()
            .roster()
            .into_iter()
            .map(|(_, member)| member)
            .chain(team.reviewers())
        {
            named.push(Named {
                team: team.id().clone(),
                repo: team.repo().clone(),
                task: member.task().clone(),
                agent: member.agent().agent_name(),
                status: member.status(),
                closed: settled(member),
            });
        }
    }
    named
}

/// Every directory of the form `worktrees/<repo>/<task>` on disk, sorted by path. An absent `worktrees/` directory
/// holds no worktree yet.
pub(crate) fn on_disk(home: &Home) -> std::io::Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    let repos = match std::fs::read_dir(home.worktrees_dir()) {
        Ok(repos) => repos,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(paths),
        Err(error) => return Err(error),
    };
    for repo in repos {
        let repo = repo?;
        if !repo.file_type()?.is_dir() {
            continue;
        }
        for task in std::fs::read_dir(repo.path())? {
            let task = task?;
            if task.file_type()?.is_dir() {
                paths.push(task.path());
            }
        }
    }
    paths.sort();
    Ok(paths)
}

/// The named worktrees that have no directory on disk: the state names them, but nothing is there.
pub(crate) fn absent(named: &[Named], disk: &[PathBuf]) -> Vec<Named> {
    named
        .iter()
        .filter(|named| !disk.iter().any(|path| names(named, path)))
        .cloned()
        .collect()
}

/// The branch checked out in the worktree at `path`, from its `HEAD` file; `None` when the `HEAD` names no branch
/// (a detached head) or the directory is not a checkout. Reading the file avoids a git process per page.
pub(crate) fn branch(path: &Path) -> std::io::Result<Option<String>> {
    let dot_git = path.join(".git");
    let git_dir = match std::fs::metadata(&dot_git) {
        Ok(metadata) if metadata.is_dir() => dot_git,
        Ok(_) => {
            // A linked worktree has a `.git` file holding `gitdir: <directory>`, relative to the worktree.
            let text = std::fs::read_to_string(&dot_git)?;
            let target =
                text.trim().strip_prefix("gitdir:").map(str::trim).ok_or_else(|| {
                    std::io::Error::new(std::io::ErrorKind::InvalidData, "a .git file without gitdir")
                })?;
            path.join(target)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let head = std::fs::read_to_string(git_dir.join("HEAD"))?;
    Ok(head.trim().strip_prefix("ref: refs/heads/").map(str::to_owned))
}

/// The branch of the worktree at `path` as the page shows it: the branch name, `none` for a detached head or a
/// directory that is not a checkout, and `unknown` when its `HEAD` cannot be read. The page shows the failure as
/// text; the reason of an unreadable file is not shown.
pub(crate) fn branch_text(path: &Path) -> String {
    match branch(path) {
        Ok(Some(name)) => name,
        Ok(None) => "none".to_owned(),
        Err(_) => "unknown".to_owned(),
    }
}

/// Starts the measurement of each directory of `paths` that is due at `now`, in the background: the page does not
/// wait for it. A measurement that fails is stored as a failure, so the page shows it.
pub(crate) fn refresh(cache: &Arc<SizeCache>, paths: &[PathBuf], now: Instant) {
    for path in paths {
        if !cache.needs_measure(path, now) {
            continue;
        }
        cache.begin(path, now);
        let cache = Arc::clone(cache);
        let path = path.clone();
        // The task is detached on purpose: its outcome is stored in the cache, and a panic in the measurement is
        // stored as a failure too, so no result is lost.
        drop(tokio::spawn(async move {
            let blocking = path.clone();
            let outcome = match tokio::task::spawn_blocking(move || measure(&blocking)).await {
                Ok(Ok(measured)) => Some(measured),
                // The reason of a failed measurement is not shown: the page says the worktree cannot be measured.
                Ok(Err(_)) | Err(_) => None,
            };
            cache.finish(&path, outcome);
        }));
    }
}

/// One row per directory on disk, with the named task of the directory when the state has one; a directory no task
/// names is an orphan.
pub(crate) fn rows(named: Vec<Named>, disk: Vec<PathBuf>) -> Vec<Row> {
    // Each named worktree belongs to one directory, so a directory takes its named task out of the pool.
    let mut pool = named;
    disk.into_iter()
        .map(|path| {
            let named = pool
                .iter()
                .position(|named| names(named, &path))
                .map(|index| pool.swap_remove(index));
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
    let repo = path.parent().and_then(Path::file_name).and_then(|name| name.to_str());
    task == Some(named.task.as_str()) && repo == Some(named.repo.as_str())
}

/// Sorts the rows of the page: rows of running tasks first, then by the newest activity, newest first. A row without
/// a measurement has no activity and comes last in its group.
pub(crate) fn order(rows: &mut [Row]) {
    rows.sort_by_key(|row| {
        let running = row
            .named
            .as_ref()
            .is_some_and(|named| named.status == TaskStatus::Running);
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
        /// The decoder's reason.
        #[source]
        source: std::string::FromUtf8Error,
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
    /// The commit time git printed is outside the calendar range.
    #[error("the last commit of the worktree {path:?} is out of the calendar range")]
    CommitTime {
        /// The checkout git was started in.
        path: PathBuf,
        /// The range check's reason.
        #[source]
        source: time::error::ComponentRange,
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
    let text = String::from_utf8(log.stdout).map_err(|source| MeasureError::CommitText {
        path: path.to_owned(),
        source,
    })?;
    let seconds: i64 = text.trim().parse().map_err(|source| MeasureError::CommitNumber {
        path: path.to_owned(),
        source,
    })?;
    let time = UtcDateTime::from_unix_timestamp(seconds).map_err(|source| MeasureError::CommitTime {
        path: path.to_owned(),
        source,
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
        let (measured, failed) = slots
            .get(path)
            .map_or((None, false), |slot| (slot.measured.clone(), slot.failed));
        slots.insert(
            path.to_owned(),
            Slot {
                started: now,
                measured,
                failed,
            },
        );
    }

    /// Stores the outcome of the measurement of `path`; `None` when it failed.
    pub(crate) fn finish(&self, path: &Path, measured: Option<Measured>) {
        let mut slots = self.slots();
        // A measurement finished without a `begin` (no caller does that today) is taken to have started now.
        let started = slots.get(path).map_or_else(Instant::now, |slot| slot.started);
        let failed = measured.is_none();
        slots.insert(
            path.to_owned(),
            Slot {
                started,
                measured,
                failed,
            },
        );
    }

    /// Whether the last measurement of `path` failed.
    pub(crate) fn failed(&self, path: &Path) -> bool {
        self.slots().get(path).is_some_and(Slot::started_and_failed)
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

/// What the page shows: the rows in their order, the named worktrees with no directory, the branch of each directory
/// as text, and the directories whose last measurement failed.
#[derive(Debug, Default)]
pub(crate) struct Listing {
    /// One row per directory on disk, sorted by [`order`].
    pub(crate) rows: Vec<Row>,
    /// The named worktrees that have no directory on disk.
    pub(crate) absent: Vec<Named>,
    /// The branch of each directory, as the text the page shows.
    pub(crate) branches: BTreeMap<PathBuf, String>,
    /// The directories whose last measurement failed.
    pub(crate) failed: BTreeSet<PathBuf>,
    /// The worktrees directory; the paths on the page are shown from it.
    pub(crate) root: PathBuf,
}

/// The HTML of the worktrees page, with the ages counted from `clock`. The times are shown in `zone`, relative to
/// `now` as the other pages show them.
pub(crate) fn markup(listing: &Listing, zone: Zone, now: Option<Timestamp>, clock: Instant) -> Markup {
    let mut html = Html::new();
    html.raw("<h1>Worktrees</h1>");
    if listing.rows.is_empty() && listing.absent.is_empty() {
        html.raw("<p data-empty=\"worktrees\">No worktree yet.</p>");
        return html.finish();
    }
    html.raw("<table id=\"worktree-list\"><thead><tr><th>Path</th><th>Task</th><th>Agent</th><th>Team</th><th>Task state</th><th>Branch</th><th>Last commit</th><th>Last change</th><th>Size</th></tr></thead><tbody>");
    for row in &listing.rows {
        write_row(&mut html, row, listing, zone, now, clock);
    }
    for named in &listing.absent {
        write_absent(&mut html, named);
    }
    html.raw("</tbody></table>");
    html.finish()
}

/// Writes the row of a directory on disk.
fn write_row(html: &mut Html, row: &Row, listing: &Listing, zone: Zone, now: Option<Timestamp>, clock: Instant) {
    let name = row.path.file_name().and_then(|name| name.to_str()).unwrap_or_default();
    let state = row.named.as_ref().map_or("none", |named| named.status.as_str());
    let bytes = row
        .measured
        .as_ref()
        .map_or_else(|| "none".to_owned(), |measured| measured.bytes.to_string());
    html.raw("<tr data-worktree=\"")
        .attr(name)
        .raw("\" data-orphan=\"")
        .raw(if row.orphan { "yes" } else { "no" })
        .raw("\" data-state=\"")
        .attr(state)
        .raw("\" data-bytes=\"")
        .attr(&bytes)
        .raw("\">");
    let relative = row
        .path
        .strip_prefix(&listing.root)
        .unwrap_or(&row.path)
        .display()
        .to_string();
    html.raw("<td data-label=\"Path\">").text(&relative);
    if row.orphan {
        html.raw(" <span data-mark=\"orphan\">orphan</span>");
    }
    html.raw("</td>");
    write_named_cells(html, row.named.as_ref());
    let branch = listing.branches.get(&row.path).map_or("unknown", String::as_str);
    html.raw("<td data-label=\"Branch\">").text(branch).raw("</td>");
    let failed = listing.failed.contains(&row.path);
    let (commit, change, size) = if let Some(measured) = &row.measured {
        (
            measured
                .last_commit
                .map_or_else(|| "no commit".to_owned(), |at| shown(zone, at, now)),
            measured
                .last_change
                .map_or_else(|| "no file".to_owned(), |at| shown(zone, at, now)),
            format!("{} bytes, measured {}", measured.bytes, age(measured.at, clock)),
        )
    } else {
        let pending = if failed { "cannot be measured" } else { "measuring" };
        (pending.to_owned(), pending.to_owned(), pending.to_owned())
    };
    html.raw("<td data-label=\"Last commit\">").text(&commit).raw("</td>");
    html.raw("<td data-label=\"Last change\">").text(&change).raw("</td>");
    html.raw("<td data-label=\"Size\">").text(&size).raw("</td>");
    html.raw("</tr>");
}

/// Writes the row of a named worktree that has no directory on disk.
fn write_absent(html: &mut Html, named: &Named) {
    html.raw("<tr data-worktree=\"")
        .attr(named.task.as_str())
        .raw("\" data-orphan=\"no\" data-state=\"")
        .attr(named.status.as_str())
        .raw("\" data-bytes=\"none\">");
    html.raw("<td data-label=\"Path\">not on disk</td>");
    write_named_cells(html, Some(named));
    html.raw("<td data-label=\"Branch\">none</td>");
    for label in ["Last commit", "Last change", "Size"] {
        html.raw("<td data-label=\"").raw(label).raw("\">none</td>");
    }
    html.raw("</tr>");
}

/// Writes the task, agent, team and state cells of a row; an orphan has none of them.
fn write_named_cells(html: &mut Html, named: Option<&Named>) {
    let Some(named) = named else {
        html.raw("<td data-label=\"Task\">none</td><td data-label=\"Agent\">none</td><td data-label=\"Team\">none</td><td data-label=\"Task state\">none</td>");
        return;
    };
    html.raw("<td data-label=\"Task\"><a href=\"/task/")
        .attr(named.task.as_str())
        .raw("\">")
        .text(named.task.as_str())
        .raw("</a></td>");
    html.raw("<td data-label=\"Agent\"><a href=\"/model/")
        .attr(named.agent.as_str())
        .raw("\">")
        .text(named.agent.as_str())
        .raw("</a></td>");
    html.raw("<td data-label=\"Team\"><a href=\"/team/")
        .attr(named.team.as_str())
        .raw("\">")
        .text(named.team.as_str())
        .raw("</a></td>");
    html.raw("<td data-label=\"Task state\"><span data-closed=\"")
        .raw(if named.closed { "yes" } else { "no" })
        .raw("\">")
        .text(named.status.as_str())
        .raw(if named.closed { " (closed)" } else { "" })
        .raw("</span></td>");
}

/// How long ago `at` was, as the page shows the age of a measurement.
fn age(at: Instant, clock: Instant) -> String {
    let seconds = clock.saturating_duration_since(at).as_secs();
    if seconds < 120 {
        format!("{seconds} s ago")
    } else {
        format!("{} min ago", seconds / 60)
    }
}

#[cfg(test)]
mod tests;
