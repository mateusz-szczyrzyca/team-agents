//! The page `/info`: the versions of the build, the repositories on disk with their path, their `.git` size and local
//! branches, and their remote branches and open pull requests from GitHub, which are kept for a minute. Read-only:
//! nothing here writes into `AGENTS_HOME` or into a repository.

mod disk;

pub(crate) use disk::repositories;

use std::collections::BTreeMap;
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use agent_core::ids::BranchName;
use agent_core::local_time::Zone;
use agent_core::state::{InvalidTimestamp, Timestamp};
use agent_runtime::github::{
    ApiBase, GitHub, GitHubSettings, Jitter, Readiness, RemotePullRequest, RepoSlug, RetryPolicy,
};
use agent_runtime::settings::{Settings, SettingsError};
use agent_runtime::store::Home;

use crate::html::{Html, Markup};
use crate::when::shown;
use crate::worktrees::{self, Branch, Checkout, Links, Outcome, SizeCache};

/// How long a remote answer, a reply or a failure, is kept before GitHub is asked again.
pub(crate) const REMOTE_TTL: Duration = Duration::from_mins(1);

/// How long one GitHub call may take before the page shows its line instead of the answer.
const GITHUB_TIMEOUT: Duration = Duration::from_secs(10);

/// How long connecting to GitHub may take before the page shows its line instead of the answer.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// The crates of this build that the page shows, each with its version as its manifest gave it at build time (the
/// `agent` crate's through the build script of this crate). The version of the running daemon is not here: the daemon
/// writes it to neither the state nor the history.
pub(crate) const VERSIONS: [(&str, &str); 4] = [
    ("agent-web", crate::VERSION),
    ("agent-core", agent_core::VERSION),
    ("agent-runtime", agent_runtime::VERSION),
    ("agent", env!("AGENT_CRATE_VERSION")),
];

/// One local branch of a repository, as `git for-each-ref` lists it with the last commit on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LocalBranch {
    /// The name of the branch, without `refs/heads/`.
    pub(crate) name: String,
    /// The time of the last commit on the branch, the order of the page.
    pub(crate) committed: Timestamp,
    /// The short ID of the last commit on the branch.
    pub(crate) commit: String,
    /// The subject line of the last commit on the branch.
    pub(crate) subject: String,
}

/// Why the output of `git for-each-ref` cannot be read.
#[derive(Debug, thiserror::Error)]
pub(crate) enum BranchListError {
    /// A line does not have the four tab-separated fields: name, commit time, short commit ID and subject.
    #[error("a branch line does not have four fields: {line:?}")]
    Fields {
        /// The line as git wrote it.
        line: String,
    },
    /// The commit time is not a whole number of seconds.
    #[error("a branch line has a commit time that is not a number: {line:?}")]
    Number {
        /// The line as git wrote it.
        line: String,
        /// Why the time was refused.
        source: std::num::ParseIntError,
    },
    /// The commit time is a number of seconds that the calendar cannot hold.
    #[error("a branch line has a commit time out of range: {line:?}")]
    Moment {
        /// The line as git wrote it.
        line: String,
        /// Why the time was refused.
        source: time::error::ComponentRange,
    },
    /// The moment is outside the years a timestamp of the harness holds.
    #[error("a branch line has a commit time the harness cannot hold: {line:?}")]
    Stamp {
        /// The line as git wrote it.
        line: String,
        /// Why the time was refused.
        source: InvalidTimestamp,
    },
}

/// Reads the output of `git for-each-ref` with the fields name, commit time in seconds, short commit ID and subject,
/// separated by tabs, one branch per line. The subject keeps any tab it holds.
///
/// # Errors
/// [`BranchListError`] for a line that is not four fields or whose time is not a moment the harness holds.
pub(crate) fn parse_branches(text: &str) -> Result<Vec<LocalBranch>, BranchListError> {
    text.lines().filter(|line| !line.is_empty()).map(parse_branch).collect()
}

/// Reads one line of the output of `git for-each-ref`; see [`parse_branches`].
fn parse_branch(line: &str) -> Result<LocalBranch, BranchListError> {
    let fields: Vec<&str> = line.splitn(4, '\t').collect();
    let [name, seconds, commit, subject] = fields.as_slice() else {
        return Err(BranchListError::Fields { line: line.to_owned() });
    };
    let seconds: i64 = seconds.parse().map_err(|source| BranchListError::Number {
        line: line.to_owned(),
        source,
    })?;
    let moment = time::UtcDateTime::from_unix_timestamp(seconds).map_err(|source| BranchListError::Moment {
        line: line.to_owned(),
        source,
    })?;
    let committed = Timestamp::from_utc(moment).map_err(|source| BranchListError::Stamp {
        line: line.to_owned(),
        source,
    })?;
    Ok(LocalBranch {
        name: (*name).to_owned(),
        committed,
        commit: (*commit).to_owned(),
        subject: (*subject).to_owned(),
    })
}

/// Orders the branches for the page: the newest last commit first; branches with the same time by name.
pub(crate) fn order_branches(branches: &mut [LocalBranch]) {
    branches.sort_by(|left, right| {
        right
            .committed
            .cmp(&left.committed)
            .then_with(|| left.name.cmp(&right.name))
    });
}

/// The local branches of a repository as the page shows them: the list, or why git could not give it.
#[derive(Debug, Clone)]
pub(crate) enum LocalBranches {
    /// The branches, newest last commit first.
    Listed(Vec<LocalBranch>),
    /// git could not list them; the page shows this line for the repository and goes on with the others.
    Unavailable {
        /// What went wrong, for the human.
        reason: String,
    },
}

/// What GitHub said about a repository: its remote branches and open pull requests, or why it could not say.
#[derive(Debug, Clone)]
pub(crate) enum Remote {
    /// GitHub answered.
    Known {
        /// The branches of the repository on GitHub.
        branches: Vec<BranchName>,
        /// The open pull requests of the repository.
        pulls: Vec<RemotePullRequest>,
    },
    /// GitHub could not be asked or did not answer; the page shows this line instead of the lists.
    Unavailable {
        /// What went wrong, for the human. Never the token.
        reason: String,
    },
}

/// A remote answer and the moment it was read.
#[derive(Debug, Clone)]
struct Cached {
    /// When the answer was read.
    at: Instant,
    /// The answer.
    remote: Remote,
}

/// The remote answers of the repositories, by `owner/name`, each kept for [`REMOTE_TTL`]. Shared by the requests of the
/// page: the lock is held only for a lookup or an insert, never while GitHub is asked.
#[derive(Debug, Default)]
pub(crate) struct RemoteCache {
    /// The answers, by repository.
    entries: Mutex<BTreeMap<String, Cached>>,
}

impl RemoteCache {
    /// The answer kept for `repository` when it was read less than [`REMOTE_TTL`] before `now`.
    pub(crate) fn fresh(&self, repository: &str, now: Instant) -> Option<Remote> {
        let entries = self.entries();
        let cached = entries.get(repository)?;
        let age = now.checked_duration_since(cached.at)?;
        (age < REMOTE_TTL).then(|| cached.remote.clone())
    }

    /// Keeps `remote` as the answer for `repository`, read at `now`, in place of any earlier one.
    pub(crate) fn store(&self, repository: String, now: Instant, remote: Remote) {
        self.entries().insert(repository, Cached { at: now, remote });
    }

    /// The map of the answers. A panic while the lock was held leaves the map whole, since every change is one insert.
    fn entries(&self) -> MutexGuard<'_, BTreeMap<String, Cached>> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// What the page keeps between requests: the GitHub answers and the sizes of the `.git` directories.
#[derive(Debug, Default)]
pub(crate) struct Cache {
    /// The answers of GitHub, by repository.
    remote: Arc<RemoteCache>,
    /// The sizes of the `.git` directories, measured in the background as the worktrees page measures its trees.
    sizes: Arc<SizeCache>,
    /// The sizes of the worktrees: the cache of the worktrees page, so a tree is measured once for both pages.
    worktrees: Arc<SizeCache>,
}

impl Cache {
    /// A cache that reads and refreshes the worktree sizes in `worktrees`, the cache the worktrees page uses.
    pub(crate) fn sharing(worktrees: Arc<SizeCache>) -> Self {
        Self {
            worktrees,
            ..Self::default()
        }
    }
}

/// The size of the `.git` directory of a repository as the page shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum GitSize {
    /// The directory has not been measured yet.
    Measuring,
    /// The bytes the directory takes on disk.
    Bytes(u64),
    /// The measurement failed, for this reason.
    Failed(&'static str),
}

/// What the page shows of one repository.
#[derive(Debug, Clone)]
pub(crate) struct RepoView {
    /// The name of the repository: the directory of its worktrees.
    pub(crate) name: String,
    /// The root of the repository's checkout.
    pub(crate) path: PathBuf,
    /// The local branches, or why they cannot be shown.
    pub(crate) branches: LocalBranches,
    /// What GitHub said about the repository.
    pub(crate) remote: Remote,
    /// The size of its `.git` directory.
    pub(crate) git_size: GitSize,
    /// Its worktrees on disk (`worktrees/<repo>/<task>`), with their sizes as the worktrees page measures them.
    pub(crate) worktrees: Vec<WorktreeView>,
}

/// One worktree of a repository as the info page shows it.
#[derive(Debug, Clone)]
pub(crate) struct WorktreeView {
    /// The name of its directory: the task it was made for.
    pub(crate) task: String,
    /// The bytes it takes on disk, or why they are not known yet.
    pub(crate) size: GitSize,
    /// The branch checked out in the worktree.
    pub(crate) branch: Branch,
    /// The GitHub comparison URL, when origin has the branch.
    pub(crate) github_link: Option<String>,
}

impl WorktreeView {
    /// The view of the worktree of `task`, `size` on disk, with `head` checked out.
    pub(crate) fn new(task: String, size: GitSize, head: WorktreeHead) -> Self {
        let (branch, github_link) = match head {
            WorktreeHead::OnBranch { name, compare } => (Branch::On(name), compare),
            WorktreeHead::Detached => (Branch::Detached, None),
            WorktreeHead::NotACheckout => (Branch::NotACheckout, None),
            WorktreeHead::Unreadable(kind) => (Branch::Unreadable(kind), None),
        };
        Self {
            task,
            size,
            branch,
            github_link,
        }
    }
}

/// What a worktree of the info page has checked out, with the links the page gives it: only a branch has a diff and
/// a GitHub comparison.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum WorktreeHead {
    /// A branch of this name.
    OnBranch {
        /// The name of the branch.
        name: String,
        /// The GitHub comparison URL of the branch, when origin has it.
        compare: Option<String>,
    },
    /// A commit, no branch.
    Detached,
    /// The directory has no `.git`: it is not a checkout.
    NotACheckout,
    /// The `HEAD` could not be read, for this reason.
    Unreadable(std::io::ErrorKind),
}

impl WorktreeHead {
    /// The head of a worktree on `branch`; `compare` is the GitHub comparison URL of the branch, and a worktree on no
    /// branch has none.
    pub(crate) fn new(branch: Branch, compare: Option<String>) -> Self {
        match branch {
            Branch::On(name) => Self::OnBranch { name, compare },
            Branch::Detached => Self::Detached,
            Branch::NotACheckout => Self::NotACheckout,
            Branch::Unreadable(kind) => Self::Unreadable(kind),
        }
    }
}

/// A size in bytes for a reader: binary units with one decimal, `512 B`, `1.5 KiB`, `12.3 GiB`.
pub(crate) fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KiB", "MiB", "GiB", "TiB"];
    let mut unit = None;
    let mut divisor: u128 = 1;
    for name in UNITS {
        if u128::from(bytes) < divisor.saturating_mul(1024) {
            break;
        }
        divisor = divisor.saturating_mul(1024);
        unit = Some(name);
    }
    let Some(unit) = unit else {
        return format!("{bytes} B");
    };
    // Tenths of the unit, rounded to the nearest; integers only, so no float cast loses precision.
    let tenths = u128::from(bytes).saturating_mul(10).saturating_add(divisor / 2) / divisor;
    format!("{}.{} {unit}", tenths / 10, tenths % 10)
}

/// Orders `worktrees` as the page lists them: the measured ones largest first, then those that cannot be measured,
/// then those not measured yet; the task names break ties.
pub(crate) fn order_worktrees(worktrees: &mut [WorktreeView]) {
    /// The place of a size: measured before failed before measuring, larger before smaller.
    fn rank(size: &GitSize) -> (u8, std::cmp::Reverse<u64>) {
        match size {
            GitSize::Bytes(bytes) => (0, std::cmp::Reverse(*bytes)),
            GitSize::Failed(_) => (1, std::cmp::Reverse(0)),
            GitSize::Measuring => (2, std::cmp::Reverse(0)),
        }
    }
    worktrees.sort_by(|left, right| {
        rank(&left.size)
            .cmp(&rank(&right.size))
            .then_with(|| left.task.cmp(&right.task))
    });
}

/// The size of a measured tree as the page shows it, from the outcome in a size cache.
fn size_of(outcome: Option<Outcome>) -> GitSize {
    match outcome {
        None => GitSize::Measuring,
        Some(Outcome::Measured(measured)) => GitSize::Bytes(measured.bytes),
        Some(Outcome::Failed(failure)) => GitSize::Failed(failure.text()),
    }
}

/// The worktrees among `checkouts` (`worktrees/<repo>/<task>`) of the repository `name`, with their sizes in `sizes`,
/// in the page's order. `links` provides GitHub comparison URLs for pushed branches.
fn worktrees_of(name: &str, checkouts: &[Checkout], sizes: &SizeCache, links: &Links) -> Vec<WorktreeView> {
    let mut views: Vec<WorktreeView> = checkouts
        .iter()
        .filter(|checkout| {
            checkout
                .path
                .parent()
                .and_then(|repo| repo.file_name())
                .is_some_and(|repo| repo == name)
        })
        .map(|checkout| {
            WorktreeView::new(
                checkout
                    .path
                    .file_name()
                    .map_or_else(String::new, |task| task.to_string_lossy().into_owned()),
                size_of(sizes.outcome(&checkout.path)),
                WorktreeHead::new(checkout.branch.clone(), links.get(&checkout.path).cloned()),
            )
        })
        .collect();
    order_worktrees(&mut views);
    views
}

/// Builds the views of the repositories found on disk: their `.git` sizes and the sizes of their worktrees among
/// `checkouts` from the cache, and their GitHub answers, asked again only when the cache holds none less than
/// [`REMOTE_TTL`] old.
pub(crate) async fn views(
    home: &Home,
    found: Vec<disk::Found>,
    checkouts: &[Checkout],
    cache: &Cache,
    now: Instant,
) -> Vec<RepoView> {
    let settings = Arc::new(Settings::load(home).await);
    let git_dirs: Vec<PathBuf> = found
        .iter()
        .filter_map(|entry| match entry {
            disk::Found::Checkout(repo) => Some(repo.git_dir.clone()),
            disk::Found::Unreadable { .. } => None,
        })
        .collect();
    let checkout_paths: Vec<PathBuf> = checkouts.iter().map(|c| c.path.clone()).collect();
    worktrees::refresh_with(&cache.sizes, &git_dirs, now, worktrees::measure_size);
    worktrees::refresh(&cache.worktrees, &checkout_paths, now);
    let links = worktrees::github_links(checkouts);
    // Every repository is asked at once, so a GitHub that does not answer costs one timeout, not one per repository.
    let mut asking = tokio::task::JoinSet::new();
    let mut indexes = BTreeMap::new();
    for (index, entry) in found.iter().enumerate() {
        // A checkout git cannot read has no GitHub origin to ask about; its line is written below.
        let disk::Found::Checkout(repo) = entry else {
            continue;
        };
        let (cache, settings, repo) = (Arc::clone(&cache.remote), Arc::clone(&settings), repo.clone());
        let task = asking.spawn(async move { remote_of(&cache, &settings, &repo, now).await });
        indexes.insert(task.id(), index);
    }
    let mut answers: Vec<Option<Remote>> = vec![None; found.len()];
    while let Some(joined) = asking.join_next_with_id().await {
        let (id, remote) = match joined {
            Ok((id, remote)) => (id, remote),
            // A task that panicked gives its repository a line with the cause; the others are not lost.
            Err(error) => (
                error.id(),
                Remote::Unavailable {
                    reason: format!("the question to GitHub failed inside the dashboard: {error}"),
                },
            ),
        };
        if let Some(slot) = indexes.get(&id).and_then(|index| answers.get_mut(*index)) {
            *slot = Some(remote);
        }
    }
    found
        .into_iter()
        .zip(answers)
        .map(|(entry, remote)| match entry {
            disk::Found::Checkout(repo) => {
                let git_size = size_of(cache.sizes.outcome(&repo.git_dir));
                let worktrees = worktrees_of(&repo.name, checkouts, &cache.worktrees, &links);
                RepoView {
                    name: repo.name,
                    path: repo.path,
                    branches: repo.branches,
                    remote: remote.unwrap_or_else(|| Remote::Unavailable {
                        reason: String::from("the question to GitHub has no answer"),
                    }),
                    git_size,
                    worktrees,
                }
            }
            disk::Found::Unreadable { name, path, reason } => RepoView {
                worktrees: worktrees_of(&name, checkouts, &cache.worktrees, &links),
                name,
                path,
                branches: LocalBranches::Unavailable { reason: reason.clone() },
                remote: Remote::Unavailable {
                    reason: String::from("the checkout cannot be read, so GitHub is not asked about it"),
                },
                git_size: GitSize::Failed("the checkout cannot be read"),
            },
        })
        .collect()
}

/// The GitHub answer for `repo`: the cached one when it is fresh, otherwise a new one, which is then kept.
async fn remote_of(
    cache: &RemoteCache,
    settings: &Result<Settings, SettingsError>,
    repo: &disk::Repository,
    now: Instant,
) -> Remote {
    let Some(slug) = &repo.github else {
        return Remote::Unavailable {
            reason: String::from("the origin of this repository is not on GitHub"),
        };
    };
    let key = slug.to_string();
    if let Some(remote) = cache.fresh(&key, now) {
        return remote;
    }
    let remote = match settings {
        Ok(settings) => ask_github(settings, slug).await,
        Err(error) => Remote::Unavailable {
            reason: format!("the settings cannot be read: {error}"),
        },
    };
    cache.store(key, now, remote.clone());
    remote
}

/// Asks GitHub for the branches and the open pull requests of `slug`, with the token and the API address of the
/// settings. Every failure is the line of the page, never an error of the page.
async fn ask_github(settings: &Settings, slug: &RepoSlug) -> Remote {
    let Some(token) = settings.secrets.github_token() else {
        return Remote::Unavailable {
            reason: String::from("no GitHub token in secrets.toml: the remote branches and pull requests are not read"),
        };
    };
    let github = settings.config.github();
    let base = match &github.api_base {
        Some(url) => match url.as_str().parse::<ApiBase>() {
            Ok(base) => base,
            Err(error) => {
                return Remote::Unavailable {
                    reason: format!("the API address in agents.toml is not usable: {error}"),
                };
            }
        },
        None => ApiBase::public(),
    };
    // The page does not retry: a call that fails is the line, and the next request after a minute asks again.
    let github_settings = GitHubSettings {
        base,
        timeout: GITHUB_TIMEOUT,
        connect_timeout: CONNECT_TIMEOUT,
        retry: RetryPolicy {
            max_attempts: NonZeroU32::MIN,
            base_delay: Duration::from_secs(1),
            max_delay: Duration::from_secs(1),
            jitter: Jitter::None,
        },
    };
    let client = match GitHub::new(github_settings, slug.clone(), token, &github.trusted_accounts) {
        Ok(client) => client,
        Err(error) => {
            return Remote::Unavailable {
                reason: format!("the GitHub client cannot be made: {error}"),
            };
        }
    };
    let branches = match client.list_branches().await {
        Ok(branches) => branches,
        Err(error) => {
            return Remote::Unavailable {
                reason: format!("GitHub did not list the branches: {error}"),
            };
        }
    };
    match client.list_open_pull_requests().await {
        Ok(pulls) => Remote::Known { branches, pulls },
        Err(error) => Remote::Unavailable {
            reason: format!("GitHub did not list the pull requests: {error}"),
        },
    }
}

/// The HTML of the page: the versions, then every repository with its path, `.git` size, branches and GitHub's answer.
/// Times are shown in `zone`, relative to `now` as the other pages show them.
pub(crate) fn markup(repos: &[RepoView], zone: Zone, now: Option<Timestamp>) -> Markup {
    let mut html = Html::new();
    html.raw("<h1>Info</h1><section id=\"versions\"><h2>Versions</h2><ul>");
    for (name, version) in VERSIONS {
        html.raw("<li data-crate=\"")
            .attr(name)
            .raw("\">")
            .text(&format!("{name} {version}"))
            .raw("</li>");
    }
    html.raw("<li data-daemon=\"running\">")
        .text(
            "the running daemon's version: not recorded in the state or the history, so the dashboard does not show it",
        )
        .raw("</li></ul></section>");
    if repos.is_empty() {
        html.raw("<p id=\"no-repositories\">")
            .text("No repository is on disk: no worktree of a repository is in the worktrees directory.")
            .raw("</p>");
    }
    for repo in repos {
        write_repo(&mut html, repo, zone, now);
    }
    html.finish()
}

/// Writes the section of one repository; see [`markup`].
fn write_repo(html: &mut Html, repo: &RepoView, zone: Zone, now: Option<Timestamp>) {
    let path = repo.path.display().to_string();
    html.raw("<section class=\"repo\" data-repo=\"")
        .attr(&repo.name)
        .raw("\"><h2>")
        .text(&repo.name)
        .raw("</h2><p data-path=\"")
        .attr(&path)
        .raw("\">")
        .text(&path)
        .raw("</p><p data-git-size=\"")
        .attr(&git_size_attr(&repo.git_size))
        .raw("\">")
        .text(&git_size_text(&repo.git_size))
        .raw("</p>");
    write_worktrees(html, &repo.worktrees);
    html.raw("<h3>Local branches</h3><ul>");
    match &repo.branches {
        LocalBranches::Listed(branches) => {
            for branch in branches {
                let line = format!(
                    "{} — {} — {} {}",
                    branch.name,
                    shown(zone, branch.committed, now),
                    branch.commit,
                    branch.subject
                );
                html.raw("<li data-branch=\"")
                    .attr(&branch.name)
                    .raw("\">")
                    .text(&line)
                    .raw("</li>");
            }
        }
        LocalBranches::Unavailable { reason } => {
            html.raw("<li data-local=\"unavailable\">").text(reason).raw("</li>");
        }
    }
    html.raw("</ul><h3>Remote branches and pull requests on GitHub</h3>");
    match &repo.remote {
        Remote::Unavailable { reason } => {
            html.raw("<p data-remote=\"unavailable\">").text(reason).raw("</p>");
        }
        Remote::Known { branches, pulls } => {
            html.raw("<p data-remote=\"known\">")
                .text(&format!(
                    "{} remote branches, {} open pull requests",
                    branches.len(),
                    pulls.len()
                ))
                .raw("</p><ul>");
            for branch in branches {
                html.raw("<li data-remote-branch=\"")
                    .attr(branch.as_str())
                    .raw("\">")
                    .text(branch.as_str())
                    .raw("</li>");
            }
            html.raw("</ul><ul>");
            for pull in pulls {
                write_pull(html, pull);
            }
            html.raw("</ul>");
        }
    }
    html.raw("</section>");
}

/// Writes one open pull request of a repository as a list item linking to it.
fn write_pull(html: &mut Html, pull: &RemotePullRequest) {
    let number = pull.number.to_string();
    let draft = if pull.readiness == Readiness::Draft {
        " (draft)"
    } else {
        ""
    };
    html.raw("<li data-pull=\"")
        .attr(&number)
        .raw("\"><a href=\"")
        .attr(&pull.url)
        .raw("\">")
        .text(&format!("PR #{number}{draft}"))
        .raw("</a> ")
        .text(&pull.title)
        .raw("</li>");
}

/// Writes the worktrees of a repository: their count and total size, then each one with its size.
fn write_worktrees(html: &mut Html, worktrees: &[WorktreeView]) {
    let total: u64 = worktrees
        .iter()
        .filter_map(|view| match view.size {
            GitSize::Bytes(bytes) => Some(bytes),
            GitSize::Measuring | GitSize::Failed(_) => None,
        })
        .fold(0, u64::saturating_add);
    let measuring = worktrees.iter().filter(|view| view.size == GitSize::Measuring).count();
    let failed = worktrees
        .iter()
        .filter(|view| matches!(view.size, GitSize::Failed(_)))
        .count();
    let mut summary = match worktrees.len() {
        0 => String::from("no worktree on disk"),
        1 => format!("1 worktree, {}", human_size(total)),
        count => format!("{count} worktrees, {}", human_size(total)),
    };
    if measuring > 0 {
        summary.push_str(", ");
        summary.push_str(&measuring.to_string());
        summary.push_str(" being measured");
    }
    if failed > 0 {
        summary.push_str(", ");
        summary.push_str(&failed.to_string());
        summary.push_str(" cannot be measured");
    }
    html.raw("<h3>Worktrees</h3><p data-worktrees-count=\"")
        .text(&worktrees.len().to_string())
        .raw("\" data-worktrees-bytes=\"")
        .text(&total.to_string())
        .raw("\">")
        .text(&summary)
        .raw(" · <a href=\"/worktrees\">all worktrees</a></p>");
    if worktrees.is_empty() {
        return;
    }
    html.raw("<ul class=\"worktree-sizes\">");
    for view in worktrees {
        let (attr, text) = match &view.size {
            GitSize::Bytes(bytes) => (bytes.to_string(), human_size(*bytes)),
            GitSize::Measuring => (String::from("measuring"), String::from("being measured")),
            GitSize::Failed(reason) => (String::from("failed"), format!("cannot be measured, {reason}")),
        };
        html.raw("<li data-worktree=\"")
            .attr(&view.task)
            .raw("\" data-worktree-size=\"")
            .attr(&attr)
            .raw("\">");
        html.text(&format!("{} — {text}", view.task));
        match &view.branch {
            Branch::On(name) => {
                html.raw(" — ")
                    .text(name)
                    .raw(" <a href=\"/diff/")
                    .attr(&view.task)
                    .raw("\">diff</a>");
                if let Some(url) = &view.github_link {
                    html.raw(" <a href=\"").attr(url).raw("\">GitHub</a>");
                }
            }
            Branch::Detached | Branch::NotACheckout | Branch::Unreadable(_) => {
                html.text(&format!(" — {}", view.branch.text()));
            }
        }
        html.raw("</li>");
    }
    html.raw("</ul>");
}

/// The value of the `data-git-size` attribute of a size: `measuring`, `failed`, or the bytes.
fn git_size_attr(size: &GitSize) -> String {
    match size {
        GitSize::Measuring => String::from("measuring"),
        GitSize::Bytes(bytes) => bytes.to_string(),
        GitSize::Failed(_) => String::from("failed"),
    }
}

/// The text of a size on the page.
fn git_size_text(size: &GitSize) -> String {
    match size {
        GitSize::Measuring => String::from(".git: being measured"),
        GitSize::Bytes(bytes) => format!(".git: {}", human_size(*bytes)),
        GitSize::Failed(reason) => format!(".git: cannot be measured, {reason}"),
    }
}

#[cfg(test)]
mod tests;
