//! `agent run`: starts a task or a team on the repository the command is run in.
//!
//! The command line names the agents and gives the task: as the last word, or in a file (`-f`). The repository is the
//! one the current directory is in, and its name is the name of its `origin` remote (`[repos.NAME]` of the
//! configuration). The daemon makes the team and its worktrees; this command asks and prints what started and where.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::str::FromStr;

use agent_core::config::{AbsolutePath, Config, ConfigError, InvalidValue, MAX_CONFIG_BYTES, RepoName};
use agent_core::ids::{AgentName, InvalidName};
use agent_core::prompt::{AutopilotPrompt, PromptError, Variables, VariablesError};
use agent_core::protocol::{
    AgentList, AgentListError, Client, Command, Reply, RunRequest, SharedAgent, ShowRequest, Target,
};
use agent_core::state::{ItemPhase, MergeMode, Round, TaskListText, Team};
use agent_core::task_list::{MAX_TASK_LIST_BYTES, SuspectLine, TaskListError, WorkerStepsError, suspect_item_lines};
use agent_runtime::git::{CommitIdentity, Git, GitError};
use agent_runtime::settings::{Settings, SettingsError};
use agent_runtime::store::Home;
use agent_runtime::text_file::{TextFileError, read_text_file};

use super::status::{kind_of, round_line};
use crate::client::{ClientError, Connection};

/// What starts the first line of a task list that names its coordinator.
const COORDINATOR_PREFIX: &str = "Coordinator:";

/// The byte order mark some editors put at the start of a file; the task list parser does not count it.
const BYTE_ORDER_MARK: char = '\u{feff}';

/// What the command line of `agent run` says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RunInput {
    /// Explicit permission from `--allow-unpushed-base`.
    pub(crate) allow_unpushed_base: bool,
    /// The words that are not options: the agents, and the task when there is no file.
    pub(crate) words: Vec<String>,
    /// The file with the task list, from `-f`.
    pub(crate) file: Option<PathBuf>,
    /// The coordinator asked for, from `--coordinator`.
    pub(crate) coordinator: Option<AgentName>,
    /// What happens to an approved pull request: `--no-merge` stops before the merge.
    pub(crate) merge: MergeMode,
}

/// Why the words of the command line are not agents and a task.
#[derive(Debug, thiserror::Error)]
pub(crate) enum WordsError {
    /// No agent is named.
    #[error("name at least one agent")]
    NoAgents,
    /// The task is missing: neither a last word nor a file.
    #[error("give the task as the last argument, or in a file with -f")]
    NoTask,
    /// A word is not an agent name.
    #[error("{word:?} is not an agent name")]
    Agent {
        /// The word.
        word: String,
        /// What is wrong with it.
        source: InvalidName,
    },
    /// The agents are not a valid list.
    #[error(transparent)]
    Agents(#[from] AgentListError),
}

/// Why `agent run` failed.
#[derive(Debug, thiserror::Error)]
pub(crate) enum RunError {
    /// The configuration of the home or a rules file of `repo` cannot be read or is refused.
    #[error("cannot load the configuration for the repository {repo}")]
    Settings {
        /// Repository whose advisory needed its configuration.
        repo: RepoName,
        /// Why the configuration was not loaded; boxed because the settings error is large.
        #[source]
        source: Box<SettingsError>,
    },
    /// The local roster cannot be read for the advisory.
    #[error("cannot read reviewer configuration {path:?}")]
    ReadConfig {
        /// Local configuration path.
        path: PathBuf,
        /// Read failure.
        source: TextFileError,
    },
    /// The local roster is invalid.
    #[error("invalid reviewer configuration {path:?}")]
    Config {
        /// Local configuration path.
        path: PathBuf,
        /// Configuration failure.
        source: ConfigError,
    },
    /// The local configuration with the repository's rules cannot be used for the advisory.
    #[error("cannot read reviewer configuration with its repository rules")]
    Rules(#[source] SettingsError),
    /// The warning template could not be rendered.
    #[error("cannot render reviewer rotation warning")]
    Warning(#[from] PromptError),
    /// The warning variables could not be set.
    #[error("cannot set reviewer rotation warning variables")]
    WarningVariables(#[from] VariablesError),
    /// The words of the command line do not make a task.
    #[error(transparent)]
    Words(#[from] WordsError),
    /// `--short-desc` has more than one line: it would be read as task text.
    #[error("--short-desc is one line of at most 70 characters; it has more than one line")]
    ShortDescNotOneLine,
    /// `--short-desc` was given with a task list file, which has its own `Short desc:` line.
    #[error("--short-desc is for a task given as text: put a `Short desc:` line in the file {path:?} instead")]
    ShortDescWithFile {
        /// The file.
        path: PathBuf,
    },
    /// The task list file cannot be read.
    #[error("cannot read the task list {path:?}")]
    ReadList {
        /// The file.
        path: PathBuf,
        /// What is wrong with it.
        source: TextFileError,
    },
    /// The task list file is not there.
    #[error("the task list {path:?} does not exist")]
    NoListFile {
        /// The file.
        path: PathBuf,
    },
    /// The task is not a task list.
    #[error("the task is not a valid task list")]
    List(#[from] TaskListError),
    /// A task-file worker block cannot be read.
    #[error(transparent)]
    WorkerSteps(#[from] WorkerStepsError),
    /// The task list has lines that look like items but are read as text.
    #[error(
        "the task list has lines that look like items but are not items:\n{rows}\nAn item is `[ ] N.M Title` at column 0 under a feature `N. Title`. Write it so, or indent the line to keep it as text.",
        rows = suspect_rows(.0)
    )]
    SuspectItems(Vec<SuspectLine>),
    /// The current directory is not an absolute path of UTF-8 text.
    #[error("the directory {directory:?} cannot be used")]
    Directory {
        /// The directory.
        directory: PathBuf,
        /// What is wrong with it, if the text was refused.
        source: Option<InvalidValue>,
    },
    /// The directory is in no repository, or git cannot say.
    #[error("cannot find the repository of {directory:?}: run agent in a git checkout")]
    Checkout {
        /// The directory.
        directory: PathBuf,
        /// What git said.
        source: GitError,
    },
    /// The repository has no `origin`.
    #[error("the repository has no remote named origin: its name is the name of origin, as in [repos.NAME]")]
    NoOrigin(#[source] GitError),
    /// The URL of `origin` names no repository.
    #[error("the URL of origin, {url:?}, names no repository")]
    RepoName {
        /// The URL, without the credentials it may hold.
        url: String,
        /// What is wrong with the last part of it.
        source: Option<InvalidValue>,
    },
    /// The daemon could not be asked, or refused.
    #[error(transparent)]
    Client(#[from] ClientError),
    /// The daemon answered with something else than what was asked.
    #[error("the daemon answered with {kind}, not with the team that started")]
    UnexpectedReply {
        /// What it answered.
        kind: &'static str,
    },
    /// The output cannot be written.
    #[error("cannot write what started")]
    Output(#[source] io::Error),
}

/// The rows of the message of [`RunError::SuspectItems`]: `  line N: TEXT` for each suspect line, one per line.
fn suspect_rows(lines: &[SuspectLine]) -> String {
    lines
        .iter()
        .map(|suspect| format!("  line {}: {}", suspect.line, suspect.text))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The agents and the task the words of a command line say: all words are agents when a file holds the task, else the
/// last word is the task.
///
/// # Errors
/// [`WordsError`].
pub(crate) fn split_words(words: &[String], file_given: bool) -> Result<(AgentList, Option<String>), WordsError> {
    let (agent_words, task) = if file_given {
        (words, None)
    } else {
        match words.split_last() {
            Some((task, agents)) => (agents, Some(task.clone())),
            None => return Err(WordsError::NoAgents),
        }
    };
    if agent_words.is_empty() {
        return Err(if task.is_some() {
            WordsError::NoTask
        } else {
            WordsError::NoAgents
        });
    }
    let agents = agent_words
        .iter()
        .map(|word| {
            word.parse::<AgentName>().map_err(|source| WordsError::Agent {
                word: word.clone(),
                source,
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok((AgentList::try_from(agents)?, task))
}

/// The name of the repository whose `origin` is at `url`: the last part of its path, without `.git`.
///
/// # Errors
/// [`RunError::RepoName`] when the URL names nothing, or what it names is not a repository name.
pub(crate) fn repo_name_of(url: &str) -> Result<RepoName, RunError> {
    // The path of the URL: after the authority of `scheme://authority/path`, after the host of `host:path`.
    let path = if let Some((_, rest)) = url.split_once("://") {
        rest.split_once('/').map_or("", |(_, path)| path)
    } else if let Some((_, path)) = url.split_once(':') {
        path
    } else {
        url
    };
    let trimmed = path.trim_end_matches('/');
    let last = trimmed.rsplit_once('/').map_or(trimmed, |(_, last)| last);
    let name = last.strip_suffix(GIT_SUFFIX).unwrap_or(last);
    if name.is_empty() {
        return Err(RunError::RepoName {
            url: without_credentials(url),
            source: None,
        });
    }
    name.parse().map_err(|source| RunError::RepoName {
        url: without_credentials(url),
        source: Some(source),
    })
}

/// `url` as it can be shown: without the user and password of `scheme://user:password@host/path`, which can be a token.
fn without_credentials(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_owned();
    };
    let (authority, path) = rest
        .split_once('/')
        .map_or((rest, None), |(authority, path)| (authority, Some(path)));
    let host = authority.rsplit_once('@').map_or(authority, |(_, host)| host);
    match path {
        Some(path) => format!("{scheme}://{host}/{path}"),
        None => format!("{scheme}://{host}"),
    }
}

/// What the name of a repository's directory on a server ends with.
const GIT_SUFFIX: &str = ".git";

/// What started, as text: the team, and a line for each of its tasks with where it works.
///
/// `rounds` chooses the team's rounds to print; a member's current item is printed only when its round is one of them.
fn render_team(home: &Home, team: &Team, rounds: impl Fn(&Round) -> bool) -> String {
    let roster = team.crew().roster();
    let role_width = roster.iter().map(|(role, _)| role.to_string().len()).max().unwrap_or(0);
    let agent_width = roster
        .iter()
        .map(|(_, member)| member.agent().name().len())
        .max()
        .unwrap_or(0);
    let mut lines = vec![format!(
        "team {} started on {}, merge: {}\n",
        team.id(),
        team.repo(),
        team.merge().as_str()
    )];
    if let Some(base) = team.unpushed_base() {
        lines.push(format!(
            "  allowed unpushed base {}: {} commits absent from origin/{}; first: {:.7} — {}\n",
            base.branch,
            base.count,
            base.branch,
            base.first.as_str(),
            base.subject
        ));
    }
    lines.extend(
        team.allowances()
            .iter()
            .map(|allowance| format!("  Allow: {}\n", allowance.as_str())),
    );
    for (role, member) in roster {
        let item = team.items().iter().find_map(|progress| match progress.phase() {
            ItemPhase::InProgress { assignee, .. } | ItemPhase::Fixing { assignee, .. }
                if assignee.as_str() == member.agent().name() =>
            {
                Some(progress.id())
            }
            ItemPhase::Pending
            | ItemPhase::InProgress { .. }
            | ItemPhase::InReview { .. }
            | ItemPhase::Fixing { .. }
            | ItemPhase::Approved { .. }
            | ItemPhase::Done { .. } => None,
        });
        // A current item is hidden only when its round is not printed; an item with no round has none to hide it.
        let item = item.filter(|item| team.round_of(*item).is_none_or(&rounds));
        let with_item = item.map_or_else(String::new, |item| format!("  item {item}"));
        lines.push(format!(
            "  {}  {:<role_width$}  {:<agent_width$}  {}{with_item}\n",
            member.task(),
            role.to_string(),
            member.agent().name(),
            home.worktree_dir(team.repo(), member.task()).display(),
        ));
    }
    // The rounds come after the tasks, whose lines are the first of the output.
    lines.extend(
        team.rounds()
            .iter()
            .filter(|round| rounds(round))
            .map(|round| format!("  {}\n", round_line(round))),
    );
    lines.concat()
}

/// What started, as text: the team and all of its rounds.
///
/// In production `start` prints [`render_started_as_formed`]; this one stays for the tests that pin every round.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "kept for the tests that pin render_started's output; start prints render_started_as_formed"
    )
)]
pub(crate) fn render_started(home: &Home, team: &Team) -> String {
    render_team(home, team, |_| true)
}

/// What started, as it was formed: without the rounds a member opened after the team started.
pub(crate) fn render_started_as_formed(home: &Home, team: &Team) -> String {
    render_team(home, team, |round| round.opened_at() == team.created_at())
}

/// A line for each agent of a team that has just started that is in another open team too: its messages there are not
/// for its session here, `agent say` to it names the task, and when its tier has a run limit its task here waits while
/// its run there goes on (or goes to another agent when `[replacement] agents` and `busy_after` allow a hand-over).
fn render_shared(
    shared: &[SharedAgent],
    team: &Team,
    limits: &agent_core::config::Limits,
    replacement: &agent_core::config::Replacement,
) -> String {
    use agent_core::decide::slot::{RunLimit, limit_for};
    use agent_core::kinds::Tier;

    let roster = team.crew().roster();
    let lines: Vec<String> = shared
        .iter()
        .map(|found| {
            let tier = roster
                .iter()
                .find(|(_, member)| member.agent().name() == found.agent.as_str())
                .map_or(Tier::Normal, |(_, member)| member.agent().tier());
            let may_hand_over =
                tier != Tier::Worker && replacement.busy_after() > 0 && !replacement.agents().is_empty();
            let wait = match (limit_for(limits, tier), may_hand_over) {
                (RunLimit::Unlimited, _) => "",
                (RunLimit::AtMost(one), false) if one.get() == 1 => {
                    ", and its task here waits while its run there goes on"
                }
                (RunLimit::AtMost(one), true) if one.get() == 1 => {
                    ", and its task here waits while its run there goes on or goes to another agent"
                }
                (RunLimit::AtMost(_), false) => ", and its task here waits when its limit of runs is reached",
                (RunLimit::AtMost(_), true) => {
                    ", and its task here waits or goes to another agent when its limit of runs is reached"
                }
            };
            format!(
                "  {} is also in the open team {} (task {}): its messages there do not reach this team{wait}\n",
                found.agent, found.team, found.task
            )
        })
        .collect();
    lines.concat()
}

/// The words of `agent run` with the task, the last of them, given the header line `Short desc: <desc>` when `desc` is
/// asked for with `--short-desc`. The line goes after a `Coordinator:` line, which has to be the first.
///
/// # Errors
/// [`RunError::ShortDescWithFile`] when the task is in `file`: its own header says what it is.
pub(crate) fn words_with_short_desc(
    words: Vec<String>,
    file: Option<&Path>,
    desc: Option<&str>,
) -> Result<Vec<String>, RunError> {
    let Some(desc) = desc else {
        return Ok(words);
    };
    if let Some(path) = file {
        return Err(RunError::ShortDescWithFile {
            path: path.to_path_buf(),
        });
    }
    if desc.contains(['\n', '\r']) {
        return Err(RunError::ShortDescNotOneLine);
    }
    let mut words = words;
    // One word is only an agent: the missing task is refused later, with its own message.
    if words.len() >= 2
        && let Some(task) = words.last_mut()
    {
        *task = task_with_short_desc(task, desc);
    }
    Ok(words)
}

/// The text of a task list `text` with the header line `Short desc: <desc>`: after the first nonblank line when that is
/// the `Coordinator:` line, which only counts as the first, as the parser reads it, and before everything else.
fn task_with_short_desc(text: &str, desc: &str) -> String {
    let line = format!("Short desc: {desc}\n");
    let body = text.strip_prefix(BYTE_ORDER_MARK).unwrap_or(text);
    let mut offset = 0;
    for physical in body.split_inclusive('\n') {
        offset += physical.len();
        if physical.trim().is_empty() {
            continue;
        }
        if physical.starts_with(COORDINATOR_PREFIX) {
            let (head, rest) = body.split_at(offset);
            let end = if head.ends_with('\n') { "" } else { "\n" };
            return format!("{head}{end}{line}{rest}");
        }
        break;
    }
    format!("{line}{body}")
}

/// The request that starts what `input` says in the repository `directory` is in: nothing is asked of the daemon yet.
///
/// # Errors
/// [`RunError`] for words that make no task, a task list that cannot be read or parsed or has lines that look like
/// items but are not items, and a directory that is in no
/// repository or in one without an `origin`.
pub(crate) async fn prepare(directory: &Path, input: RunInput) -> Result<RunRequest, RunError> {
    let (agents, inline) = split_words(&input.words, input.file.is_some())?;
    let text = match (&input.file, inline) {
        (Some(path), _) => read_list(path).await?,
        (None, Some(text)) => text,
        (None, None) => return Err(WordsError::NoTask.into()),
    };
    let task_list = TaskListText::new(text)?;
    let suspect = suspect_item_lines(task_list.text());
    if !suspect.is_empty() {
        return Err(RunError::SuspectItems(suspect));
    }
    for item in task_list.list().items() {
        task_list.list().worker_steps(item.id)?;
    }
    let (checkout, repo) = repository(directory).await?;
    Ok(RunRequest {
        allow_unpushed_base: input.allow_unpushed_base,
        repo,
        checkout,
        agents,
        task_list,
        coordinator: input.coordinator,
        merge: input.merge,
    })
}

/// Asks the daemon, through `connection`, to start `request`, and writes what started to `out`.
///
/// # Errors
/// [`RunError`].
pub(crate) async fn start(
    connection: &mut Connection,
    home: &Home,
    request: RunRequest,
    out: &mut impl Write,
) -> Result<(), RunError> {
    let warning = rotation_warning_for(home, &request.agents, &request.repo).await?;
    // The advisory reads the configuration of the request's repository before the daemon starts the team: a rules
    // file that cannot be loaded then stops the command before anything runs, not after the team is running.
    let (limits, replacement) = local_config_of_repo(home, &request.repo).await?;
    // The daemon fetches the base from `origin` before it starts anything, which may take longer than an ordinary
    // request: it bounds that wait itself, and a client that gave up first would hide a team that starts anyway.
    let reply = connection
        .request_until_answered(Client::Cli, Command::Run(request))
        .await?;
    let Reply::Started { team, shared, .. } = reply else {
        return Err(RunError::UnexpectedReply { kind: kind_of(&reply) });
    };
    let shown = connection
        .request(
            Client::Cli,
            Command::Show(ShowRequest {
                target: Target::Team(team),
            }),
        )
        .await?;
    let Reply::Team { team } = shown else {
        return Err(RunError::UnexpectedReply { kind: kind_of(&shown) });
    };
    out.write_all(render_started_as_formed(home, &team).as_bytes())
        .map_err(RunError::Output)?;
    out.write_all(render_shared(&shared, &team, &limits, &replacement).as_bytes())
        .map_err(RunError::Output)?;
    if let Some(warning) = warning {
        out.write_all(warning.as_bytes()).map_err(RunError::Output)?;
    }
    out.flush().map_err(RunError::Output)
}

/// Reads the local configuration of `home`, when `agents.toml` exists there.
///
/// # Errors
/// [`RunError`] when the file cannot be read or is invalid.
async fn local_config(home: &Home) -> Result<Option<Config>, RunError> {
    let path = home.config_file();
    let file = read_text_file(&path, MAX_CONFIG_BYTES)
        .await
        .map_err(|source| RunError::ReadConfig {
            path: path.clone(),
            source,
        })?;
    // A client-only home may use a daemon with its own configuration: only that daemon validates the roster.
    let Some(file) = file else {
        return Ok(None);
    };
    Config::from_toml_str(&file.text)
        .map(Some)
        .map_err(|source| RunError::Config { path, source })
}

/// The `[limits]` and `[replacement]` of `repo`: its rules file laid over `agents.toml`; the defaults when there is
/// no `agents.toml` (a client-only home may use a daemon with its own configuration).
///
/// # Errors
/// [`RunError::Settings`] when `agents.toml` or a rules file cannot be read or a configuration refused.
async fn local_config_of_repo(
    home: &Home,
    repo: &RepoName,
) -> Result<(agent_core::config::Limits, agent_core::config::Replacement), RunError> {
    // The rules of every repository are read, not only this one's: a repository may be valid through the rules of
    // another file only when the parser sees them all, as the daemon does.
    let config = Settings::load_home_config_for(home, repo)
        .await
        .map_err(|source| RunError::Settings {
            repo: repo.clone(),
            source: Box::new(source),
        })?;
    Ok(config.map_or_else(
        || {
            (
                agent_core::config::Limits::default(),
                agent_core::config::Replacement::default(),
            )
        },
        |config| (config.limits().clone(), config.replacement()),
    ))
}

/// Optional advisory for homes whose local configuration cannot provide disjoint review pairs.
///
/// # Errors
/// [`RunError`] when the local configuration or warning cannot be read or rendered.
#[cfg(test)]
async fn rotation_warning(home: &Home, agents: &AgentList) -> Result<Option<String>, RunError> {
    let Some(config) = local_config(home).await? else {
        return Ok(None);
    };
    rotation_warning_text(&config, agents)
}

/// Optional advisory for the repository `repo`, whose rules file sets its review policy.
///
/// # Errors
/// [`RunError`] when the local configuration or warning cannot be read or rendered.
async fn rotation_warning_for(home: &Home, agents: &AgentList, repo: &RepoName) -> Result<Option<String>, RunError> {
    let config = match Settings::load_config_for(home, repo).await {
        Ok(config) => config,
        Err(SettingsError::MissingConfig { .. }) => return Ok(None),
        Err(source) => return Err(RunError::Rules(source)),
    };
    rotation_warning_text(&config, agents)
}

/// The rotation warning for `agents` under `config`, if its roster cannot provide disjoint review pairs.
fn rotation_warning_text(config: &Config, agents: &AgentList) -> Result<Option<String>, RunError> {
    if !agent_core::decide::team::needs_review_rotation_warning(config, agents) {
        return Ok(None);
    }
    let values = Variables::new().with("reviews", config.review().min_first_full_reviews().get().to_string())?;
    let text = AutopilotPrompt::NoticeReviewRotation.spec().render(
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../prompts/harness/review/notice-rotation.md"
        )),
        &values,
    )?;
    Ok(Some(text.lines().collect::<Vec<_>>().join(" ")))
}

/// The text of the task list file at `path`.
async fn read_list(path: &Path) -> Result<String, RunError> {
    match read_text_file(path, MAX_TASK_LIST_BYTES).await {
        Ok(Some(file)) => Ok(file.text),
        Ok(None) => Err(RunError::NoListFile {
            path: path.to_path_buf(),
        }),
        Err(source) => Err(RunError::ReadList {
            path: path.to_path_buf(),
            source,
        }),
    }
}

/// The root of the checkout `directory` is in, and the name of its repository.
async fn repository(directory: &Path) -> Result<(AbsolutePath, RepoName), RunError> {
    let text = directory.to_str().ok_or_else(|| RunError::Directory {
        directory: directory.to_path_buf(),
        source: None,
    })?;
    let here = AbsolutePath::from_str(text).map_err(|source| RunError::Directory {
        directory: directory.to_path_buf(),
        source: Some(source),
    })?;
    // Only questions are asked of git: no commit is made, so the identity is a placeholder.
    let git = Git::new(
        here,
        CommitIdentity::new(IDENTITY_NAME.to_owned(), IDENTITY_EMAIL.to_owned(), None),
    );
    let root = git.toplevel().await.map_err(|source| RunError::Checkout {
        directory: directory.to_path_buf(),
        source,
    })?;
    let url = git.origin_url().await.map_err(RunError::NoOrigin)?;
    Ok((root, repo_name_of(&url)?))
}

/// The name of the placeholder identity of the questions this command asks git.
const IDENTITY_NAME: &str = "agent";

/// The e-mail of the placeholder identity.
const IDENTITY_EMAIL: &str = "agent@localhost.invalid";

#[cfg(test)]
mod tests;

#[cfg(test)]
mod short_desc_tests;

#[cfg(test)]
mod rules_limits_tests;
