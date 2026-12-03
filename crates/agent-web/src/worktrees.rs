//! The page `/worktrees`: every worktree of the harness on disk and in the state, with its task, branch, times and
//! size. Read-only: nothing here writes into `AGENTS_HOME`.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use time::UtcDateTime;

use agent_core::config::RepoName;
use agent_core::ids::{AgentName, TaskId, TeamId};
use agent_core::local_time::Zone;
use agent_core::state::{State, Timestamp};
use agent_core::status::TaskStatus;
use agent_runtime::store::Home;

use crate::closed::status_is_over;
use crate::html::{Html, Markup};
use crate::state_word::state_word;
use crate::when::shown;

/// How long a measurement of a worktree is kept before the page measures it again.
pub(crate) const REFRESH_EVERY: Duration = Duration::from_mins(5);

/// How long one git command may run before it is killed and the measurement fails.
const GIT_TIMEOUT: Duration = Duration::from_secs(30);

/// How often a running git command is looked at while the measurement waits for it.
const GIT_POLL: Duration = Duration::from_millis(20);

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
    /// Where the task is now: running tasks are listed first, and an over task makes its worktree `closed`.
    pub(crate) status: TaskStatus,
}

impl Named {
    /// Whether the task is over, so that its worktree is no longer in use.
    pub(crate) fn closed(&self) -> bool {
        status_is_over(self.status)
    }

    /// The directory of the worktree of this task under `home`.
    fn directory(&self, home: &Home) -> PathBuf {
        home.worktree_dir(&self.repo, &self.task)
    }
}

/// Who a directory of the worktrees belongs to.
#[derive(Debug, Clone)]
pub(crate) enum Owner {
    /// The state names the directory for a task.
    Task(Named),
    /// No task of the state names the directory: it is a leftover on disk.
    Orphan,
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

/// Why a measurement failed, in words that name no path: the page shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Failure {
    /// A directory or a file of the tree could not be read.
    Unreadable,
    /// The git command could not be started or waited for.
    GitUnavailable,
    /// The git command ran and failed.
    GitFailed,
    /// The git command did not finish within [`GIT_TIMEOUT`] and was killed.
    GitTimedOut,
    /// A time of the tree is outside the calendar or unreadable text.
    BadTime,
    /// The measuring task stopped without an answer.
    Stopped,
}

impl Failure {
    /// The text of the page for this failure.
    pub(crate) fn text(self) -> &'static str {
        match self {
            Self::Unreadable => "a file cannot be read",
            Self::GitUnavailable => "git cannot be run",
            Self::GitFailed => "git failed",
            Self::GitTimedOut => "git took too long",
            Self::BadTime => "a time is unusable",
            Self::Stopped => "the measurement stopped",
        }
    }
}

/// The result of one finished measurement.
#[derive(Debug, Clone)]
pub(crate) enum Outcome {
    /// The tree was measured.
    Measured(Measured),
    /// The tree could not be measured, for this reason.
    Failed(Failure),
}

/// One line of the page: a worktree on disk.
#[derive(Debug, Clone)]
pub(crate) struct Row {
    /// The directory of the worktree.
    pub(crate) path: PathBuf,
    /// The task that works in the directory, or none.
    pub(crate) owner: Owner,
    /// The branch checked out in the directory.
    pub(crate) branch: Branch,
    /// The last finished measurement kept by the cache; `None` until the first one finishes.
    pub(crate) outcome: Option<Outcome>,
}

/// The cache state of one worktree.
#[derive(Debug, Clone)]
enum Slot {
    /// A measurement is running; the last finished one, if there is one, is still shown meanwhile.
    Running {
        /// When the running measurement was started.
        started: Instant,
        /// The outcome of the measurement before this one.
        previous: Option<Outcome>,
    },
    /// The last measurement finished.
    Done {
        /// When that measurement was started.
        started: Instant,
        /// What it found.
        outcome: Outcome,
    },
}

/// The measurements of the worktrees, kept between two page requests.
#[derive(Debug, Default)]
pub(crate) struct SizeCache {
    /// The slots by directory. The lock guards only the map: no measurement runs while it is held.
    slots: Mutex<BTreeMap<PathBuf, Slot>>,
}

impl SizeCache {
    /// Records that the measurement of `path` starts at `now` and answers `true`, when none is running and the last
    /// one is [`REFRESH_EVERY`] or more old (or there is none). The check and the record are one step, so two
    /// requests never both start a measurement.
    pub(crate) fn try_begin(&self, path: &Path, now: Instant) -> bool {
        let mut slots = self.slots();
        let previous = match slots.get(path) {
            None => None,
            Some(Slot::Running { .. }) => return false,
            Some(Slot::Done { started, outcome }) => {
                if now.saturating_duration_since(*started) < REFRESH_EVERY {
                    return false;
                }
                Some(outcome.clone())
            }
        };
        slots.insert(path.to_owned(), Slot::Running { started: now, previous });
        true
    }

    /// Stores the outcome of the measurement of `path`. A path the cache has dropped meanwhile is left out.
    fn finish(&self, path: &Path, outcome: Outcome) {
        if let Some(slot) = self.slots().get_mut(path) {
            let started = match slot {
                Slot::Running { started, .. } | Slot::Done { started, .. } => *started,
            };
            *slot = Slot::Done { started, outcome };
        }
    }

    /// Drops the slots of the directories that are not in `paths`: their worktrees are gone.
    fn prune(&self, paths: &[PathBuf]) {
        let keep: BTreeSet<&PathBuf> = paths.iter().collect();
        self.slots().retain(|path, _| keep.contains(path));
    }

    /// The last finished outcome for `path`; `None` while the first measurement is not finished.
    pub(crate) fn outcome(&self, path: &Path) -> Option<Outcome> {
        match self.slots().get(path)? {
            Slot::Running { previous, .. } => previous.clone(),
            Slot::Done { outcome, .. } => Some(outcome.clone()),
        }
    }

    /// The map of slots. A poisoned lock is recovered: the map holds only finished copies of values, so a panic
    /// elsewhere cannot leave it half-written.
    fn slots(&self) -> MutexGuard<'_, BTreeMap<PathBuf, Slot>> {
        self.slots.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Starts the measurement of each directory of `paths` that is due at `now`, one after another in one background
/// task: the page does not wait for it, and a slow tree does not make the others compete for the disk. The slots of
/// directories that are gone are dropped. Answers how many measurements it started.
pub(crate) fn refresh(cache: &Arc<SizeCache>, paths: &[PathBuf], now: Instant) -> usize {
    refresh_with(cache, paths, now, measure)
}

/// How a due directory is measured by [`refresh_with`].
pub(crate) type Measurer = fn(&Path) -> Result<Measured, MeasureError>;

/// [`refresh`] with the measurement `gauge`, for a tree that is not a worktree.
pub(crate) fn refresh_with(cache: &Arc<SizeCache>, paths: &[PathBuf], now: Instant, gauge: Measurer) -> usize {
    cache.prune(paths);
    let due: Vec<PathBuf> = paths
        .iter()
        .filter(|path| cache.try_begin(path, now))
        .cloned()
        .collect();
    let started = due.len();
    measure_in_background(cache, due, gauge);
    started
}

/// Starts the measurement of the one directory `path` when it is due at `now`, and answers the last finished outcome
/// the cache holds for it. Unlike [`refresh`] it prunes nothing: the task page measures one worktree and must not drop
/// the measurements of the others, which the worktrees page shows.
pub(crate) fn refresh_one(cache: &Arc<SizeCache>, path: &Path, now: Instant) -> Option<Outcome> {
    if cache.try_begin(path, now) {
        measure_in_background(cache, vec![path.to_owned()], measure);
    }
    cache.outcome(path)
}

/// Measures the directories of `due` one after another in a background task, storing every outcome in `cache`. The
/// caller has recorded each of them as running with [`SizeCache::try_begin`].
fn measure_in_background(cache: &Arc<SizeCache>, due: Vec<PathBuf>, gauge: Measurer) {
    if due.is_empty() {
        return;
    }
    let cache = Arc::clone(cache);
    // The task is detached on purpose: every outcome, a panic of the measurement too, is stored in the cache, so no
    // result is lost and the page reads it from there.
    drop(tokio::spawn(async move {
        for path in due {
            let blocking = path.clone();
            let outcome = match tokio::task::spawn_blocking(move || gauge(&blocking)).await {
                Ok(Ok(measured)) => Outcome::Measured(measured),
                Ok(Err(error)) => Outcome::Failed(error.failure()),
                // The measuring thread panicked or was cancelled: that is the failure the page shows.
                Err(_stopped) => Outcome::Failed(Failure::Stopped),
            };
            cache.finish(&path, outcome);
        }
    }));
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
            });
        }
    }
    named
}

/// A directory of the form `worktrees/<repo>/<task>` on disk, with the branch checked out in it.
#[derive(Debug, Clone)]
pub(crate) struct Checkout {
    /// The directory.
    pub(crate) path: PathBuf,
    /// The branch checked out in it.
    pub(crate) branch: Branch,
}

/// Every directory of the form `worktrees/<repo>/<task>` on disk, sorted by path. An absent `worktrees/` directory
/// holds no worktree yet.
pub(crate) fn on_disk(home: &Home) -> std::io::Result<Vec<Checkout>> {
    let mut paths = Vec::new();
    let repos = match std::fs::read_dir(home.worktrees_dir()) {
        Ok(repos) => repos,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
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
    Ok(paths
        .into_iter()
        .map(|path| Checkout {
            branch: branch(&path),
            path,
        })
        .collect())
}

/// What a worktree has checked out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Branch {
    /// A branch of this name.
    On(String),
    /// A commit, no branch.
    Detached,
    /// The directory has no `.git`: it is not a checkout.
    NotACheckout,
    /// The `HEAD` could not be read, for this reason.
    Unreadable(std::io::ErrorKind),
}

impl Branch {
    /// The text of the page for the branch.
    pub(crate) fn text(&self) -> String {
        match self {
            Self::On(name) => name.clone(),
            Self::Detached => "detached".to_owned(),
            Self::NotACheckout => "none".to_owned(),
            Self::Unreadable(kind) => format!("unreadable: {kind}"),
        }
    }
}

/// The branch checked out in the worktree at `path`, from its `HEAD` file: reading the file avoids a git process
/// per directory and request.
pub(crate) fn branch(path: &Path) -> Branch {
    let head = match head_text(path) {
        Ok(Some(head)) => head,
        Ok(None) => return Branch::NotACheckout,
        Err(error) => return Branch::Unreadable(error.kind()),
    };
    match head.trim().strip_prefix("ref: refs/heads/") {
        Some(name) => Branch::On(name.to_owned()),
        None => Branch::Detached,
    }
}

/// The text of the `HEAD` of the checkout at `path`; `None` when the directory has no `.git`.
fn head_text(path: &Path) -> std::io::Result<Option<String>> {
    let dot_git = path.join(".git");
    let git_dir = match std::fs::metadata(&dot_git) {
        Ok(metadata) if metadata.is_dir() => dot_git,
        Ok(_) => {
            // A linked worktree has a `.git` file holding `gitdir: <directory>`; a relative one is the worktree's.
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
    std::fs::read_to_string(git_dir.join("HEAD")).map(Some)
}

/// What the page shows: the rows in their order and the named worktrees that have no directory.
#[derive(Debug, Default)]
pub(crate) struct Listing {
    /// One row per directory on disk, sorted by [`order`].
    pub(crate) rows: Vec<Row>,
    /// The named worktrees that have no directory on disk.
    pub(crate) absent: Vec<Named>,
    /// The worktrees directory; the paths on the page are shown from it.
    pub(crate) root: PathBuf,
}

/// The listing of the directories `disk` against the tasks `named`, with the outcomes the cache holds. A directory
/// that is the worktree of a named task belongs to it; every other directory is an orphan.
pub(crate) fn listing(home: &Home, named: Vec<Named>, disk: Vec<Checkout>, cache: &SizeCache) -> Listing {
    let mut pool: BTreeMap<PathBuf, Named> = named.into_iter().map(|named| (named.directory(home), named)).collect();
    let mut rows: Vec<Row> = disk
        .into_iter()
        .map(|checkout| Row {
            owner: pool.remove(&checkout.path).map_or(Owner::Orphan, Owner::Task),
            outcome: cache.outcome(&checkout.path),
            path: checkout.path,
            branch: checkout.branch,
        })
        .collect();
    order(&mut rows);
    Listing {
        rows,
        // What is left in the pool has no directory.
        absent: pool.into_values().collect(),
        root: home.worktrees_dir(),
    }
}

/// The page of GitHub that compares `branch` of the repository `slug` with `main`.
pub(crate) fn compare_url(slug: &agent_runtime::github::RepoSlug, branch: &str) -> String {
    format!("https://github.com/{slug}/compare/main...{branch}")
}

/// The GitHub comparison of the branch of each worktree whose branch origin has, by worktree directory.
pub(crate) type Links = BTreeMap<PathBuf, String>;

/// The [`Links`] of the worktrees `disk`. The worktrees of one repository (`worktrees/<repo>/*`) share its refs, so git
/// is asked twice per repository, not per worktree: for the origin and for the branches origin has. A repository
/// whose origin is not on GitHub, or that git cannot read, gets no link: the page shows its branches as text, which is
/// what it showed before links existed, so the failure is not worth a line of its own.
pub(crate) fn github_links(disk: &[Checkout]) -> Links {
    let mut by_repo: BTreeMap<&Path, Vec<&Checkout>> = BTreeMap::new();
    for checkout in disk {
        if let Some(repo) = checkout.path.parent() {
            by_repo.entry(repo).or_default().push(checkout);
        }
    }
    let mut links = Links::new();
    for checkouts in by_repo.values() {
        let Some(first) = checkouts.first() else {
            continue;
        };
        let Some((slug, pushed)) = origin_branches(&first.path) else {
            continue;
        };
        for checkout in checkouts {
            if let Branch::On(name) = &checkout.branch
                && pushed.contains(name)
            {
                links.insert(checkout.path.clone(), compare_url(&slug, name));
            }
        }
    }
    links
}

/// The comparison of the worktree at `path` on `branch` with `main` on GitHub, when origin is on GitHub and has
/// the branch; `None` otherwise, or when git cannot answer.
pub(crate) fn link_for(path: &Path, branch: &str) -> Option<String> {
    let (slug, pushed) = origin_branches(path)?;
    if pushed.contains(branch) {
        Some(compare_url(&slug, branch))
    } else {
        None
    }
}

/// The GitHub repository of the origin of the checkout at `path` and the branches origin has, as the checkout last
/// fetched them; `None` when the origin is not on GitHub or git cannot answer.
fn origin_branches(path: &Path) -> Option<(agent_runtime::github::RepoSlug, BTreeSet<String>)> {
    let url = git(path, &["config", "--get", "remote.origin.url"], GIT_TIMEOUT).ok()?;
    if !url.status.success() {
        return None;
    }
    let slug = agent_runtime::github::RepoSlug::from_remote_url(String::from_utf8_lossy(&url.stdout).trim()).ok()?;
    let refs = git(
        path,
        &["for-each-ref", "--format=%(refname)", "refs/remotes/origin/"],
        GIT_TIMEOUT,
    )
    .ok()?;
    if !refs.status.success() {
        return None;
    }
    let pushed = String::from_utf8_lossy(&refs.stdout)
        .lines()
        .filter_map(|line| line.strip_prefix("refs/remotes/origin/"))
        .map(str::to_owned)
        .collect();
    Some((slug, pushed))
}

/// Sorts the rows of the page: rows of running tasks first, then by the newest activity, newest first. A row without
/// a measurement has no activity and comes last in its group.
pub(crate) fn order(rows: &mut [Row]) {
    rows.sort_by_key(|row| {
        let running = matches!(&row.owner, Owner::Task(named) if named.status == TaskStatus::Running);
        (!running, Reverse(activity(row)))
    });
}

/// The newest moment the tree of `row` changed or was committed, from its measurement.
fn activity(row: &Row) -> Option<Timestamp> {
    match &row.outcome {
        Some(Outcome::Measured(measured)) => [measured.last_change, measured.last_commit].into_iter().flatten().max(),
        Some(Outcome::Failed(_)) | None => None,
    }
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
    /// The git command cannot be started, waited for or read.
    #[error("cannot run git in the worktree {path:?}")]
    Spawn {
        /// The checkout git was started in.
        path: PathBuf,
        /// The operating system's reason.
        #[source]
        source: std::io::Error,
    },
    /// The git command did not finish within its time and was killed.
    #[error("git did not finish in the worktree {path:?}")]
    GitTimeout {
        /// The checkout git was started in.
        path: PathBuf,
    },
    /// The git command for the last commit ran and failed.
    #[error("git cannot read the last commit of the worktree {path:?}: {status}")]
    GitFailed {
        /// The checkout git was started in.
        path: PathBuf,
        /// The exit status git gave.
        status: ExitStatus,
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

impl MeasureError {
    /// The failure of the page for this error: its class, without the path.
    pub(crate) fn failure(&self) -> Failure {
        match self {
            Self::Read { .. } => Failure::Unreadable,
            Self::Spawn { .. } => Failure::GitUnavailable,
            Self::GitTimeout { .. } => Failure::GitTimedOut,
            Self::GitFailed { .. } => Failure::GitFailed,
            Self::CommitText { .. } | Self::CommitNumber { .. } | Self::CommitTime { .. } | Self::Time { .. } => {
                Failure::BadTime
            }
        }
    }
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
        last_commit: last_commit(path, GIT_TIMEOUT)?,
        at: Instant::now(),
    })
}

/// Measures only the size of the tree at `path`: no git runs, so it also fits a directory that is no checkout. The
/// times of the result are `None`.
pub(crate) fn measure_size(path: &Path) -> Result<Measured, MeasureError> {
    let mut tree = Tree::default();
    walk(path, &mut tree)?;
    Ok(Measured {
        bytes: tree.bytes,
        last_change: None,
        last_commit: None,
        at: Instant::now(),
    })
}

/// Adds the size of `path` and, below it, of every entry to `tree`. Symbolic links count as themselves, never as
/// their targets, so a link cannot make the walk leave the tree or loop. An entry that vanishes during the walk is
/// not counted; the running agent of a worktree creates and deletes files all the time.
fn walk(path: &Path, tree: &mut Tree) -> Result<(), MeasureError> {
    let metadata = std::fs::symlink_metadata(path).map_err(read_error(path))?;
    tree.bytes = tree.bytes.saturating_add(metadata.blocks().saturating_mul(BLOCK_BYTES));
    if metadata.is_dir() {
        for entry in std::fs::read_dir(path).map_err(read_error(path))? {
            let entry = match entry {
                Ok(entry) => entry,
                Err(source) if source.kind() == std::io::ErrorKind::NotFound => continue,
                Err(source) => return Err(read_error(path)(source)),
            };
            skip_vanished(walk(&entry.path(), tree))?;
        }
    } else {
        let modified = metadata.modified().map_err(read_error(path))?;
        tree.newest = Some(tree.newest.map_or(modified, |newest| newest.max(modified)));
    }
    Ok(())
}

/// Turns the failure of the walk of an entry that no longer exists into success; any other failure stays.
fn skip_vanished(result: Result<(), MeasureError>) -> Result<(), MeasureError> {
    match result {
        Err(MeasureError::Read { source, .. }) if source.kind() == std::io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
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
fn last_commit(path: &Path, timeout: Duration) -> Result<Option<Timestamp>, MeasureError> {
    let head = git(path, &["rev-parse", "--verify", "--quiet", "HEAD"], timeout)?;
    if !head.status.success() {
        return Ok(None);
    }
    let log = git(path, &["log", "-1", "--format=%ct", "HEAD"], timeout)?;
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

/// What a finished git command left: its exit status and what it printed.
#[derive(Debug)]
pub(crate) struct GitOutput {
    /// How the command ended.
    pub(crate) status: ExitStatus,
    /// What it printed on its standard output.
    pub(crate) stdout: Vec<u8>,
}

/// Runs git with `arguments` in the checkout at `path` and waits at most `timeout` for it; a command that is still
/// running then is killed. Git does not look above `path`'s parent for a repository, so a directory that is no
/// checkout does not report the repository around it.
pub(crate) fn git(path: &Path, arguments: &[&str], timeout: Duration) -> Result<GitOutput, MeasureError> {
    run_git(std::ffi::OsStr::new("git"), path, arguments, timeout, u64::MAX)
}

/// [`git`] with `program` as the git to start, keeping at most `cap` bytes of its output: the rest is read and dropped.
fn run_git(
    program: &std::ffi::OsStr,
    path: &Path,
    arguments: &[&str],
    timeout: Duration,
    cap: u64,
) -> Result<GitOutput, MeasureError> {
    let io_error = |source| MeasureError::Spawn {
        path: path.to_owned(),
        source,
    };
    let mut command = Command::new(program);
    command
        .current_dir(path)
        .args(arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if let Some(parent) = path.parent() {
        command.env("GIT_CEILING_DIRECTORIES", parent);
    }
    let mut child = command.spawn().map_err(io_error)?;
    // The output is read while git runs: a command that prints more than a pipe holds would otherwise wait for a
    // reader that only starts after it has ended.
    let pipe = child.stdout.take();
    let reader = std::thread::spawn(move || match pipe {
        Some(mut pipe) => read_capped(&mut pipe, cap),
        None => Ok(Vec::new()),
    });
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait().map_err(io_error)? {
            let stdout = joined(reader).map_err(io_error)?;
            return Ok(GitOutput { status, stdout });
        }
        if Instant::now() >= deadline {
            child.kill().map_err(io_error)?;
            child.wait().map_err(io_error)?;
            // The command was killed, so its pipe is closed and the reader ends; the timeout is the answer, whatever
            // the reader got.
            drop(joined(reader));
            return Err(MeasureError::GitTimeout { path: path.to_owned() });
        }
        std::thread::sleep(GIT_POLL);
    }
}

/// The first `cap` bytes of `reader`; the rest is read and dropped, so that the writer is never blocked on a full pipe.
fn read_capped(reader: &mut impl Read, cap: u64) -> std::io::Result<Vec<u8>> {
    let mut kept = Vec::new();
    reader.by_ref().take(cap).read_to_end(&mut kept)?;
    std::io::copy(reader, &mut std::io::sink())?;
    Ok(kept)
}

/// The output the reader thread of a git command collected, or why it could not be read.
fn joined(reader: std::thread::JoinHandle<std::io::Result<Vec<u8>>>) -> std::io::Result<Vec<u8>> {
    reader.join().map_err(|payload| {
        let cause = payload
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
            .unwrap_or("no message");
        std::io::Error::other(format!("the thread that reads the output of git panicked: {cause}"))
    })?
}

/// The HTML of the worktrees page, with the ages counted from `clock`. The times are shown in `zone`, relative to
/// `now` as the other pages show them. The page itself links its branches through [`markup_linked`]; the unit tests
/// call this one.
#[cfg(test)]
pub(crate) fn markup(listing: &Listing, zone: Zone, now: Option<Timestamp>, clock: Instant) -> Markup {
    markup_linked(listing, zone, now, clock, &Links::new())
}

/// The HTML of the worktrees page, with the branches of `links` linked to their comparison on GitHub.
pub(crate) fn markup_linked(
    listing: &Listing,
    zone: Zone,
    now: Option<Timestamp>,
    clock: Instant,
    links: &Links,
) -> Markup {
    let mut html = Html::new();
    html.raw("<h1>Worktrees</h1>");
    if listing.rows.is_empty() && listing.absent.is_empty() {
        html.raw("<p data-empty=\"worktrees\">No worktree yet.</p>");
        return html.finish();
    }
    html.raw("<table id=\"worktree-list\"><thead><tr><th>Path</th><th>Task</th><th>Agent</th><th>Team</th><th>Task state</th><th>Branch</th><th>Last commit</th><th>Last change</th><th>Size</th></tr></thead><tbody>");
    for row in &listing.rows {
        write_row(&mut html, row, &listing.root, links.get(&row.path), (zone, now, clock));
    }
    for named in &listing.absent {
        write_absent(&mut html, named);
    }
    html.raw("</tbody></table>");
    html.finish()
}

/// Writes a cell of the column `label` with `text`.
fn cell(html: &mut Html, label: &'static str, text: &str) {
    html.raw("<td data-label=\"")
        .raw(label)
        .raw("\">")
        .text(text)
        .raw("</td>");
}

/// Writes the opening of a row: its data attributes for the test and the scripts.
fn open_row(html: &mut Html, name: &str, orphan: bool, state: &str, bytes: &str) {
    html.raw("<tr data-worktree=\"")
        .attr(name)
        .raw("\" data-orphan=\"")
        .raw(if orphan { "yes" } else { "no" })
        .raw("\" data-state=\"")
        .attr(state)
        .raw("\" data-bytes=\"")
        .attr(bytes)
        .raw("\">");
}

/// Writes the row of a directory on disk.
/// `link` is the comparison of its branch on GitHub, when origin has the branch; `times` how times and ages are shown.
fn write_row(
    html: &mut Html,
    row: &Row,
    root: &Path,
    link: Option<&String>,
    times: (Zone, Option<Timestamp>, Instant),
) {
    let (zone, now, clock) = times;
    let name = row.path.file_name().and_then(|name| name.to_str()).unwrap_or_default();
    let (orphan, state) = match &row.owner {
        Owner::Task(named) => (false, named.status.as_str()),
        Owner::Orphan => (true, "none"),
    };
    let measured = match &row.outcome {
        Some(Outcome::Measured(measured)) => Some(measured),
        Some(Outcome::Failed(_)) | None => None,
    };
    let bytes = measured.map_or_else(|| "none".to_owned(), |measured| measured.bytes.to_string());
    open_row(html, name, orphan, state, &bytes);
    let relative = row.path.strip_prefix(root).unwrap_or(&row.path).display().to_string();
    html.raw("<td data-label=\"Path\">").text(&relative);
    if orphan {
        html.raw(" <span data-mark=\"orphan\">orphan</span>");
    }
    html.raw("</td>");
    write_owner_cells(html, &row.owner);
    write_branch_cell(html, row, link);
    let (commit, change, size) = match &row.outcome {
        Some(Outcome::Measured(measured)) => (
            measured
                .last_commit
                .map_or_else(|| "no commit".to_owned(), |at| shown(zone, at, now)),
            measured
                .last_change
                .map_or_else(|| "no file".to_owned(), |at| shown(zone, at, now)),
            format!(
                "{}, measured {}",
                crate::info::human_size(measured.bytes),
                age(measured.at, clock)
            ),
        ),
        Some(Outcome::Failed(failure)) => {
            let text = format!("cannot be measured: {}", failure.text());
            (text.clone(), text.clone(), text)
        }
        None => {
            let text = "measuring".to_owned();
            (text.clone(), text.clone(), text)
        }
    };
    cell(html, "Last commit", &commit);
    cell(html, "Last change", &change);
    cell(html, "Size", &size);
    html.raw("</tr>");
}

/// Writes the row of a named worktree that has no directory on disk.
fn write_absent(html: &mut Html, named: &Named) {
    open_row(html, named.task.as_str(), false, named.status.as_str(), "none");
    cell(html, "Path", "not on disk");
    write_owner_cells(html, &Owner::Task(named.clone()));
    for label in ["Branch", "Last commit", "Last change", "Size"] {
        cell(html, label, "none");
    }
    html.raw("</tr>");
}

/// Writes the branch cell of a row: the branch's name, then a link to its diff with `main` and, when origin has the
/// branch, its `link` to the comparison on GitHub. A row that is not on a branch shows what it is, with no link.
fn write_branch_cell(html: &mut Html, row: &Row, link: Option<&String>) {
    html.raw("<td data-label=\"Branch\">");
    match &row.branch {
        Branch::On(name) => {
            html.raw("<span class=\"branch-name\">").text(name).raw("</span>");
            // A directory whose name is not UTF-8 is not a task's: there is no diff page to link.
            if let Some(task) = row.path.file_name().and_then(|task| task.to_str()) {
                html.raw(" <a href=\"/diff/").attr(task).raw("\">diff</a>");
            }
            if let Some(url) = link {
                html.raw(" <a href=\"").attr(url).raw("\">GitHub</a>");
            }
        }
        Branch::Detached | Branch::NotACheckout | Branch::Unreadable(_) => {
            html.text(&row.branch.text());
        }
    }
    html.raw("</td>");
}

/// Writes the task, agent, team and state cells of a row; an orphan has none of them.
fn write_owner_cells(html: &mut Html, owner: &Owner) {
    let Owner::Task(named) = owner else {
        for label in ["Task", "Agent", "Team", "Task state"] {
            cell(html, label, "none");
        }
        return;
    };
    for (label, route, id) in [
        ("Task", "/task/", named.task.as_str()),
        ("Agent", "/model/", named.agent.as_str()),
        ("Team", "/team/", named.team.as_str()),
    ] {
        html.raw("<td data-label=\"")
            .raw(label)
            .raw("\"><a href=\"")
            .raw(route)
            .attr(id)
            .raw("\">")
            .text(id)
            .raw("</a></td>");
    }
    html.raw("<td data-label=\"Task state\"><span data-closed=\"")
        .raw(if named.closed() { "yes" } else { "no" })
        .raw("\">");
    state_word(html, named.status.as_str());
    html.raw(if named.closed() { " (closed)" } else { "" })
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

/// Why the diff page of a task could not be built.
#[derive(Debug, thiserror::Error)]
pub(crate) enum DiffError {
    /// No repository directory under `worktrees/` has a directory of this task.
    #[error("no worktree for {task}")]
    NoWorktree {
        /// The task that was asked for.
        task: TaskId,
    },
    /// The repository of the worktree has no `main` branch to compare with.
    #[error("no branch main in {repo}")]
    NoMainBranch {
        /// The name of the repository's directory under `worktrees/`.
        repo: String,
    },
    /// The `worktrees/` directory or one of its entries could not be read.
    #[error("cannot read the worktrees directory for {task}")]
    Unreadable {
        /// The task that was asked for.
        task: TaskId,
        /// The failure of the file system.
        source: std::io::Error,
    },
    /// Git could not be started or did not end within [`GIT_TIMEOUT`].
    #[error("git cannot show the diff of {task}")]
    GitRun {
        /// The task that was asked for.
        task: TaskId,
        /// Why git did not give an answer.
        source: MeasureError,
    },
    /// Git ran and ended with a failure, for example on a branch with no commit yet.
    #[error("git ended with {status} for the diff of {task}")]
    GitFailed {
        /// The task that was asked for.
        task: TaskId,
        /// The exit status git gave.
        status: ExitStatus,
    },
}

impl DiffError {
    /// The kind of failure for a page that cannot show the diff, in words that name no path; `None` for the two
    /// failures that mean there is nothing to show (no worktree, no `main`).
    pub(crate) fn failure(&self) -> Option<Failure> {
        match self {
            Self::NoWorktree { .. } | Self::NoMainBranch { .. } => None,
            Self::Unreadable { .. } => Some(Failure::Unreadable),
            Self::GitRun { source, .. } => Some(source.failure()),
            Self::GitFailed { .. } => Some(Failure::GitFailed),
        }
    }
}

/// The most bytes of a patch the diff page shows: a longer one is cut at its last whole line before this.
const DIFF_MAX_BYTES: usize = 2 * 1024 * 1024;

/// The most bytes of a patch the diff page reads from git: one more than [`DIFF_MAX_BYTES`], so that a longer patch is
/// seen to be longer; the rest of git's output is read and dropped.
const DIFF_READ_BYTES: u64 = 2 * 1024 * 1024 + 1;

/// The exit status of `git rev-parse --verify --quiet` for a name that is no commit.
const MISSING_REF_EXIT: i32 = 1;

/// The worktree of a task on disk.
struct TaskWorktree {
    /// The name of its repository's directory under `worktrees/`, for the page.
    repo: String,
    /// The directory of the worktree, `worktrees/<repo>/<task>`.
    dir: PathBuf,
}

/// A patch as the page shows it: whole lines, at most [`DIFF_MAX_BYTES`].
#[derive(Debug, PartialEq, Eq)]
enum Patch {
    /// The whole patch.
    Whole(String),
    /// The first lines of a longer patch.
    Cut(String),
}

/// Builds the diff page of `task`: a heading with the task, the branch and the short commits of `main` and `HEAD`, the
/// output of `git diff --stat main...HEAD`, then the patch with a class for each kind of line. Git runs in the worktree
/// with [`GIT_TIMEOUT`] per command, and only reads.
///
/// # Errors
/// [`DiffError::NoWorktree`] when no `worktrees/<repo>/<task>` directory exists, [`DiffError::NoMainBranch`] when its
/// repository has no `main`, [`DiffError::Unreadable`] when `worktrees/` cannot be read, [`DiffError::GitRun`] when git
/// cannot be run or takes too long, and [`DiffError::GitFailed`] when one of its commands fails.
pub(crate) fn diff_markup(home: &Home, task: &TaskId) -> Result<Markup, DiffError> {
    diff_markup_with(home, task, &GitCommand::system())
}

/// The git program the diff page runs, and how long each of its commands may take.
#[derive(Debug, Clone)]
pub(crate) struct GitCommand {
    /// The program to start: `git` from the search path for the dashboard.
    program: std::ffi::OsString,
    /// How long one command may run before it is killed.
    timeout: Duration,
}

impl GitCommand {
    /// The `git` of the search path, with [`GIT_TIMEOUT`] per command.
    pub(crate) fn system() -> Self {
        Self {
            program: std::ffi::OsString::from("git"),
            timeout: GIT_TIMEOUT,
        }
    }
}

/// [`diff_markup`] with `git` as the program it runs.
///
/// # Errors
/// As [`diff_markup`].
pub(crate) fn diff_markup_with(home: &Home, task: &TaskId, git: &GitCommand) -> Result<Markup, DiffError> {
    let worktree = find_worktree(home, task)?;
    let run = |arguments: &[&str], cap: u64| diff_git(git, &worktree.dir, task, arguments, cap);
    let has_main = run_git(
        &git.program,
        &worktree.dir,
        &["rev-parse", "--verify", "--quiet", "main^{commit}"],
        git.timeout,
        u64::MAX,
    )
    .map_err(|source| DiffError::GitRun {
        task: task.clone(),
        source,
    })?;
    match has_main.status.code() {
        Some(0) => {}
        // `--verify --quiet` exits with 1 for a name that is no commit; a fatal error (no repository, a broken
        // configuration) exits otherwise and is a failure of git, not a missing branch.
        Some(MISSING_REF_EXIT) => return Err(DiffError::NoMainBranch { repo: worktree.repo }),
        Some(_) | None => {
            return Err(DiffError::GitFailed {
                task: task.clone(),
                status: has_main.status,
            });
        }
    }
    let main_commit = run(&["rev-parse", "--short", "main"], u64::MAX)?;
    let head_commit = run(&["rev-parse", "--short", "HEAD"], u64::MAX)?;
    let stat = run(&["diff", "--stat", "main...HEAD"], u64::MAX)?;
    let patch = cut_patch(&run(
        &["diff", "--no-color", "--no-ext-diff", "main...HEAD"],
        DIFF_READ_BYTES,
    )?);
    let mut html = Html::new();
    html.raw("<h1>Diff</h1><p>Task <a href=\"/task/")
        .attr(task.as_str())
        .raw("\">")
        .text(task.as_str())
        .raw("</a> · branch ")
        .text(&branch(&worktree.dir).text())
        .raw(" · main ")
        .text(main_commit.trim())
        .raw(" · HEAD ")
        .text(head_commit.trim())
        .raw("</p>");
    write_stat(&mut html, &stat);
    write_patch(&mut html, &patch, files_changed(&stat));
    Ok(html.finish())
}

/// The output of `git` with `arguments` in the worktree `dir` of `task`, its first `cap` bytes, shown as text: a patch
/// may hold bytes that are not UTF-8 (a binary file, another encoding), and the page shows them as replacement
/// characters.
fn diff_git(git: &GitCommand, dir: &Path, task: &TaskId, arguments: &[&str], cap: u64) -> Result<String, DiffError> {
    let output = run_git(&git.program, dir, arguments, git.timeout, cap).map_err(|source| DiffError::GitRun {
        task: task.clone(),
        source,
    })?;
    if !output.status.success() {
        return Err(DiffError::GitFailed {
            task: task.clone(),
            status: output.status,
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// The number of files of the output of `git diff --stat`: one line per file, then a line that sums them up.
fn files_changed(stat: &str) -> usize {
    stat.lines().count().saturating_sub(1)
}

/// The output of `git diff --stat` in `<pre id="diff-stat">`, its text unchanged; the name of each file (the part of a
/// line before its last ` | `) is the text of a `<span class="stat-file">`, so that the page names it as an element.
fn write_stat(html: &mut Html, stat: &str) {
    html.raw("<pre id=\"diff-stat\">");
    for line in stat.split_inclusive('\n') {
        match stat_file(line) {
            Some(parts) => {
                html.text(parts.lead)
                    .raw("<span class=\"stat-file\">")
                    .text(parts.file)
                    .raw("</span>")
                    .text(parts.rest);
            }
            None => {
                html.text(line);
            }
        }
    }
    html.raw("</pre>");
}

/// A line of `git diff --stat` that names a file, cut around the file's name.
struct StatLine<'a> {
    /// The blanks before the name.
    lead: &'a str,
    /// The name of the file, as git prints it (it may be shortened with `...`).
    file: &'a str,
    /// Everything after the name: the padding, ` | ` and the count of changed lines.
    rest: &'a str,
}

/// `line` cut around its file name, or `None` for a line without ` | ` (the summary line) or without a name.
fn stat_file(line: &str) -> Option<StatLine<'_>> {
    let (name, _) = line.rsplit_once(" | ")?;
    let start = name.find(|c: char| !c.is_whitespace())?;
    let (lead, from_name) = line.split_at_checked(start)?;
    let (file, rest) = from_name.split_at_checked(name.trim().len())?;
    Some(StatLine { lead, file, rest })
}

/// `patch` up to [`DIFF_MAX_BYTES`]; a longer one is cut after the last line break before the bound.
fn cut_patch(patch: &str) -> Patch {
    if patch.len() <= DIFF_MAX_BYTES {
        return Patch::Whole(patch.to_owned());
    }
    let end = patch
        .as_bytes()
        .get(..DIFF_MAX_BYTES)
        .and_then(|head| head.iter().rposition(|byte| *byte == b'\n'))
        .map_or(0, |newline| newline.saturating_add(1));
    // A line break is one byte of UTF-8, so the cut ends on a character boundary.
    Patch::Cut(patch.get(..end).map_or_else(String::new, str::to_owned))
}

/// Writes `patch` into `<pre id="diff">`, one `<span>` per line with the class of its kind, and after a cut patch the
/// line that says so with the `files` of the stat.
fn write_patch(html: &mut Html, patch: &Patch, files: usize) {
    let text = match patch {
        Patch::Whole(text) | Patch::Cut(text) => text,
    };
    html.raw("<pre id=\"diff\">");
    for line in text.lines() {
        match line_class(line) {
            Some(class) => html.raw("<span class=\"").raw(class).raw("\">"),
            None => html.raw("<span>"),
        };
        html.text(line).raw("</span>\n");
    }
    html.raw("</pre>");
    match patch {
        Patch::Whole(_) => {}
        Patch::Cut(_) => {
            html.raw("<p class=\"diff-cut\">")
                .text(&format!("diff cut at 2 MiB: {files} files changed"))
                .raw("</p>");
        }
    }
}

/// The class of a line of a patch: an added or a removed line, a hunk header, the header of a file, or none.
fn line_class(line: &str) -> Option<&'static str> {
    if line.starts_with("diff --git") {
        Some("file")
    } else if line.starts_with("@@") {
        Some("hunk")
    } else if line.starts_with('+') && !line.starts_with("+++") {
        Some("add")
    } else if line.starts_with('-') && !line.starts_with("---") {
        Some("del")
    } else {
        None
    }
}

/// The worktree `worktrees/<repo>/<task>` of `task` in the first repository directory that has it.
fn find_worktree(home: &Home, task: &TaskId) -> Result<TaskWorktree, DiffError> {
    let unreadable = |source| DiffError::Unreadable {
        task: task.clone(),
        source,
    };
    let repos = match std::fs::read_dir(home.worktrees_dir()) {
        Ok(repos) => repos,
        // No worktree was ever made in this home.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(DiffError::NoWorktree { task: task.clone() });
        }
        Err(error) => return Err(unreadable(error)),
    };
    for repo in repos {
        let repo = repo.map_err(unreadable)?;
        let dir = repo.path().join(task.as_str());
        match std::fs::metadata(&dir) {
            Ok(found) if found.is_dir() => {
                return Ok(TaskWorktree {
                    // Shown on the page only: a name that is not UTF-8 is shown with replacement characters.
                    repo: repo.file_name().to_string_lossy().into_owned(),
                    dir,
                });
            }
            // A file of that name, or none, in this repository: the worktree may be in another one.
            Ok(_) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) => {}
            Err(error) => return Err(unreadable(error)),
        }
    }
    Err(DiffError::NoWorktree { task: task.clone() })
}

#[cfg(test)]
mod tests;
