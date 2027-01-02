//! Read-only diagnostic bundles: observe a team, assess once, redact, then persist.

#[cfg(test)]
mod account_tests;
#[cfg(test)]
mod activity_tests;
mod bus;
mod collect;
mod config;
mod daemon_log;
mod github_access;
pub(crate) mod history;
pub(crate) mod machine;
mod notifications;
mod process_facts;
#[cfg(test)]
mod tests;
mod toolchain;
mod untracked;

use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;

use agent_core::account_view::AccountView;
use agent_core::config::{MAX_SECRETS_BYTES, Secrets, SecretsError};
use agent_core::debug_summary::{SummaryError, SummaryInput, SummarySection, render_command_summary_with_sandbox};
use agent_core::diagnostic_assessment::assess;
use agent_core::ids::{RoundId, TaskId, TeamId};
use agent_core::state::{InvalidTimestamp, State, StateError, Timestamp};

pub use history::HistoryCollectionError;

use crate::clock::SystemClock;
use crate::control_tokens::acquire_run_token_lock;
use crate::debug_redaction::SecretsCut;
use crate::store::Home;
use crate::text_file::{TextFileError, read_text_file};
/// Maximum state file size in bytes.
const MAX_STATE_BYTES: usize = 16 * 1024 * 1024;
/// Default inactivity threshold in minutes.
const STALE_MINUTES: u64 = 120;

/// A round, team or task whose whole team is collected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DebugTarget {
    /// A round of the team.
    Round(RoundId),
    /// The team itself.
    Team(TeamId),
    /// Any task of the team, including reviewers and workers.
    Task(TaskId),
}

/// Options for a diagnostic bundle.
#[derive(Debug, Clone)]
pub struct DebugArgs {
    /// Existing round, team or task.
    pub target: DebugTarget,
    /// Parent of the new directory; defaults to the home's `debug` directory.
    pub out: Option<PathBuf>,
    /// Inactivity threshold in minutes; defaults to 120.
    pub stale_minutes: Option<u64>,
    /// Optional daemon log path; defaults to the home's `daemon.log`.
    pub daemon_log: Option<PathBuf>,
}

/// Paths of a completed, redacted diagnostic bundle.
#[derive(Debug, Clone)]
pub struct DebugResult {
    /// Directory containing all collected artifacts.
    pub bundle_dir: PathBuf,
    /// Bounded human-readable summary.
    pub summary_path: PathBuf,
}

/// Failures that prevent a safe diagnostic bundle from being written.
#[derive(Debug, thiserror::Error)]
pub enum DebugRuntimeError {
    /// An input required before collection could not be read.
    #[error("cannot read diagnostic input {path:?}")]
    Input {
        /// Required input path.
        path: PathBuf,
        /// Bounded text reader's failure.
        source: TextFileError,
    },
    /// A required input does not exist.
    #[error("missing diagnostic input {path:?}")]
    Missing {
        /// Missing state or secrets file.
        path: PathBuf,
    },
    /// Secrets cannot safely be used for redaction.
    #[error("cannot use secrets file")]
    Secrets(#[source] SecretsError),
    /// The run token files of the home cannot be read, so the bundle could not be kept free of a live run's token.
    #[error("cannot read the run tokens of the home")]
    RunTokens(#[source] crate::control_tokens::TokenError),

    /// The blocking task that takes the run-token lock failed, so the bundle is not collected.
    #[error("cannot wait for the run-token lock")]
    LockTask(#[source] tokio::task::JoinError),
    /// The saved state violates its schema or invariants.
    #[error("cannot parse diagnostic state")]
    State(#[source] StateError),
    /// No team owns the requested ID.
    #[error("unknown diagnostic target {id}")]
    UnknownTarget {
        /// User-supplied ID.
        id: String,
    },
    /// Collection time is outside the state model's supported range.
    #[error("cannot determine collection time")]
    Clock(#[source] InvalidTimestamp),
    /// State or facts could not be serialized.
    #[error("cannot encode diagnostic facts")]
    Encode(#[source] serde_json::Error),
    /// Required facts remain too large even after compact presentation.
    #[error("cannot render diagnostic summary")]
    Summary(#[source] SummaryError),
    /// The new bundle could not be written.
    #[error("cannot write diagnostic bundle {path:?}")]
    Write {
        /// Destination path.
        path: PathBuf,
        /// Filesystem failure.
        source: std::io::Error,
    },
    /// A participant name cannot be represented in the summary.
    #[error("cannot represent participant name")]
    Name(#[source] agent_core::ids::InvalidName),
    /// The history could not be read to find the team of a task the state does not know.
    #[error("cannot read the history to find the team of {id}")]
    History {
        /// The task that was looked up.
        id: String,
        /// Why the history could not be read; boxed to keep the error small.
        source: Box<HistoryCollectionError>,
    },
    /// A worker performing blocking I/O failed.
    #[error("diagnostic I/O worker failed")]
    Worker(#[source] tokio::task::JoinError),
}

/// Resolves a target using persisted state, without asking a daemon.
///
/// # Errors
/// [`DebugRuntimeError::UnknownTarget`] when no team owns the ID.
pub fn resolve_debug_target(state: &State, target: &DebugTarget) -> Result<TeamId, DebugRuntimeError> {
    let team = match target {
        DebugTarget::Team(id) => state.team(id),
        DebugTarget::Round(id) => state.find_round(id).map(|(team, _round)| team),
        DebugTarget::Task(id) => state.find_task(id).map(|found| found.team),
    };
    team.map(|team| team.id().clone())
        .ok_or_else(|| DebugRuntimeError::UnknownTarget {
            id: match target {
                DebugTarget::Team(id) => id.to_string(),
                DebugTarget::Round(id) => id.to_string(),
                DebugTarget::Task(id) => id.to_string(),
            },
        })
}

/// Resolves a target like [`resolve_debug_target`], and a task the state does not know through the history: the team of
/// the task's latest run in the history, when the state has that team.
///
/// # Errors
/// [`DebugRuntimeError::UnknownTarget`] when neither the state nor the history names a team of the ID;
/// [`DebugRuntimeError::History`] when the history has to be read and cannot be; [`DebugRuntimeError::Worker`] when
/// the blocking read fails to finish.
pub async fn resolve_debug_target_with_history(
    home: &Home,
    state: &State,
    target: &DebugTarget,
) -> Result<TeamId, DebugRuntimeError> {
    let unknown = match resolve_debug_target(state, target) {
        Err(error @ DebugRuntimeError::UnknownTarget { .. }) => error,
        result => return result,
    };
    let DebugTarget::Task(task) = target else {
        return Err(unknown);
    };
    let path = home.history_file();
    let wanted = task.clone();
    let team = tokio::task::spawn_blocking(move || history::read_live_task_team(&path, &wanted))
        .await
        .map_err(DebugRuntimeError::Worker)?
        .map_err(|source| DebugRuntimeError::History {
            id: task.to_string(),
            source: Box::new(source),
        })?;
    match team {
        Some(team) if state.team(&team).is_some() => Ok(team),
        Some(_) | None => Err(unknown),
    }
}

/// Reads secrets strictly before any bundle or output parent is created.
///
/// # Errors
/// [`DebugRuntimeError::Input`], [`DebugRuntimeError::Missing`] or [`DebugRuntimeError::Secrets`]
/// for an unreadable, missing, oversized, malformed or insecure secrets file.
pub async fn load_debug_secrets(home: &Home) -> Result<Secrets, DebugRuntimeError> {
    let path = home.secrets_file();
    let file = required_text(&path, MAX_SECRETS_BYTES).await?;
    Secrets::parse(&file.text, file.mode).map_err(DebugRuntimeError::Secrets)
}

/// Loads persisted state without opening the store's writable lock file.
///
/// # Errors
/// [`DebugRuntimeError::Input`], [`DebugRuntimeError::Missing`] or [`DebugRuntimeError::State`].
pub async fn load_debug_state(home: &Home) -> Result<State, DebugRuntimeError> {
    let file = required_text(&home.state_file(), MAX_STATE_BYTES).await?;
    State::from_json(&file.text).map_err(DebugRuntimeError::State)
}

async fn required_text(path: &std::path::Path, limit: usize) -> Result<crate::text_file::TextFile, DebugRuntimeError> {
    read_text_file(path, limit)
        .await
        .map_err(|source| DebugRuntimeError::Input {
            path: path.to_path_buf(),
            source,
        })?
        .ok_or_else(|| DebugRuntimeError::Missing {
            path: path.to_path_buf(),
        })
}

/// Collects a team, makes one pure assessment, and writes only redacted artifacts.
///
/// `status` is the existing status command's output, or its connection/read failure. No daemon
/// mutation or history write is made. Missing optional inputs become assessment read failures.
/// An unreadable owner-token file fails collection because its contents could otherwise enter the bundle.
///
/// # Errors
/// [`DebugRuntimeError`] when required state/secrets, rendering or bundle persistence fails.
pub async fn execute_debug(
    home: &Home,
    args: DebugArgs,
    status: Option<Result<String, String>>,
    out: &mut impl Write,
) -> Result<DebugResult, DebugRuntimeError> {
    execute_debug_at(
        home,
        args,
        status,
        DebugLocation {
            zone: agent_core::local_time::Zone::Fixed(time::UtcOffset::UTC),
            checkout: None,
        },
        out,
    )
    .await
}

/// Collects a diagnostic bundle using the caller's machine presentation context.
///
/// # Errors
/// Returns [`DebugRuntimeError`] for required inputs, rendering or persistence failures.
pub async fn execute_debug_at(
    home: &Home,
    args: DebugArgs,
    status: Option<Result<String, String>>,
    location: DebugLocation,
    _out: &mut impl Write,
) -> Result<DebugResult, DebugRuntimeError> {
    execute_debug_internal(
        home,
        args,
        status,
        location,
        DebugPaths {
            procfs: std::path::Path::new("/proc"),
            temporary: &std::env::temp_dir(),
            rustup: std::path::Path::new("rustup"),
        },
        &|| {},
    )
    .await
}

#[cfg(test)]
pub(super) async fn execute_debug_with_procfs(
    home: &Home,
    args: DebugArgs,
    procfs: &std::path::Path,
    temp_dir: &std::path::Path,
) -> Result<DebugResult, DebugRuntimeError> {
    let location = DebugLocation {
        zone: agent_core::local_time::Zone::Fixed(time::UtcOffset::UTC),
        checkout: None,
    };
    execute_debug_internal(
        home,
        args,
        None,
        location,
        DebugPaths {
            procfs,
            temporary: temp_dir,
            rustup: std::path::Path::new("rustup"),
        },
        &|| {},
    )
    .await
}

/// Runs the collection as [`execute_debug`] does, but calls `paused` once the token snapshot is taken, while the lock is held.
#[cfg(test)]
pub(super) async fn execute_debug_paused_after_snapshot(
    home: &Home,
    args: DebugArgs,
    paused: &dyn Fn(),
) -> Result<DebugResult, DebugRuntimeError> {
    let location = DebugLocation {
        zone: agent_core::local_time::Zone::Fixed(time::UtcOffset::UTC),
        checkout: None,
    };
    execute_debug_internal(
        home,
        args,
        None,
        location,
        DebugPaths {
            procfs: std::path::Path::new("/proc"),
            temporary: &std::env::temp_dir(),
            rustup: std::path::Path::new("rustup"),
        },
        paused,
    )
    .await
}

/// Maximum owner credential input, matching the socket clients' bounded read.
const MAX_CONTROL_TOKEN_BYTES: usize = 4096;

/// Process and filesystem dependencies used during diagnostic collection.
#[derive(Debug, Clone, Copy)]
struct DebugPaths<'a> {
    /// Process observations supplied by the operating system.
    procfs: &'a std::path::Path,
    /// Filesystem used to report temporary-space capacity.
    temporary: &'a std::path::Path,
    /// Rustup executable used to inspect installed toolchains.
    rustup: &'a std::path::Path,
}

async fn execute_debug_internal(
    home: &Home,
    args: DebugArgs,
    status: Option<Result<String, String>>,
    location: DebugLocation,
    paths: DebugPaths<'_>,
    after_token_snapshot: &dyn Fn(),
) -> Result<DebugResult, DebugRuntimeError> {
    let secrets = load_debug_secrets(home).await?;
    let token_path = home.root().join("control.token");
    let owner = read_text_file(&token_path, MAX_CONTROL_TOKEN_BYTES)
        .await
        .map_err(|source| DebugRuntimeError::Input {
            path: token_path,
            source,
        })?;
    let owner = owner.map(|file| {
        (
            std::ffi::OsString::from("AGENT_OWNER_TOKEN"),
            std::ffi::OsString::from(file.text),
        )
    });
    // The collection holds the run-token lock from its first read of the run tokens until the bundle is written. A run
    // that starts meanwhile waits for the lock, so no token can appear after this read: the tokens cut here are all
    // the tokens the bundle can meet. The lock is taken on a blocking thread, as it may wait for a token file.
    let lock_home = home.root().to_path_buf();
    let _run_token_lock = tokio::task::spawn_blocking(move || acquire_run_token_lock(&lock_home))
        .await
        .map_err(DebugRuntimeError::LockTask)?
        .map_err(DebugRuntimeError::RunTokens)?;
    // Every live run's token is cut too: a run's output may print it, and the bundle copies that output while the run goes.
    // The names end in TOKEN, the suffix the cut keeps.
    let base_environment: Vec<(std::ffi::OsString, std::ffi::OsString)> = std::env::vars_os().chain(owner).collect();
    let live_tokens = live_run_tokens(home.root())?;
    let live_run_count = live_tokens.len();
    let cut = SecretsCut::new(&secrets, base_environment.into_iter().chain(live_tokens));
    // Called while the lock is held, after the snapshot: a test pauses the collection here to start a run mid-way.
    after_token_snapshot();
    let state = load_debug_state(home).await?;
    let id = resolve_debug_target_with_history(home, &state, &args.target).await?;
    let team = state
        .team(&id)
        .ok_or_else(|| DebugRuntimeError::UnknownTarget { id: id.to_string() })?;
    let now = Timestamp::now(&SystemClock).map_err(DebugRuntimeError::Clock)?;
    let mut collection = collect::Collection::new(
        team,
        now,
        Duration::from_secs(args.stale_minutes.unwrap_or(STALE_MINUTES).saturating_mul(60)),
    )?;
    collection.cut = cut.clone();
    collection.checkout = location.checkout;
    collection.zone = location.zone;
    collection.rustup_program = paths.rustup.to_owned();
    collection.observe(home, team, status).await?;
    observe_daemon(&mut collection, home, args.daemon_log.as_deref(), team, paths.procfs).await;
    observe_bus(&mut collection, home, team).await;
    observe_notifications(&mut collection, home, team).await;
    observe_config(&mut collection, home, &secrets).await;
    if let DebugTarget::Task(task) = &args.target {
        collection.calls(home, task).await;
    }
    observe_machine(&mut collection, home, paths.procfs, paths.temporary).await;
    let findings = assess(&collection.assessment);
    collection.summary.anomalies = findings
        .iter()
        .map(|finding| agent_core::debug_summary::SummaryAnomaly {
            message: finding.sentence(),
            command: finding.suggested_command(),
        })
        .collect();
    collection.summary.unreadable_parts = unreadable_parts(&collection);
    let calls_fact = collection.outside_calls.map_or_else(String::new, |count| {
        format!(
            "Outside calls of the task: {count} (calls.jsonl, the newest {})\n",
            collect::CALLS_KEPT
        )
    });
    collection.add(
        "facts.txt",
        format!("{calls_fact}{:#?}\n{findings:#?}", collection.assessment).into_bytes(),
    );
    let summary = compact_summary_with(
        &collection.summary,
        &collection.accounts,
        &collection.sandbox,
        location.zone,
        collection.git_notice.as_deref(),
        |text| {
            // Replacing valid UTF-8 patterns with ASCII preserves valid UTF-8.
            cut.redact_text(text)
        },
    )
    .map_err(DebugRuntimeError::Summary)?;
    // The count is a number the daemon computed, so it needs no redaction.
    let summary = with_bundle_facts(
        summary,
        collection.outside_calls,
        collection.require_token,
        live_run_count,
        collection.github_access.as_deref(),
        collection.run_limits.as_deref(),
    );
    let parent = args.out.unwrap_or_else(|| home.root().join("debug"));
    collect::persist(
        collection,
        cut,
        parent,
        format!("debug-{id}-{}", now.as_utc().unix_timestamp()),
        summary,
    )
    .await
}

fn short(text: &str, limit: usize) -> String {
    let mut chars = text.chars();
    let prefix: String = chars.by_ref().take(limit).collect();
    if chars.next().is_some() {
        format!("{prefix}… [full facts in facts.txt]")
    } else {
        prefix
    }
}

#[cfg(test)]
fn compact_summary(input: &SummaryInput) -> Result<String, SummaryError> {
    let empty_sandbox = std::collections::BTreeMap::new();
    compact_summary_with(
        input,
        &[],
        &empty_sandbox,
        agent_core::local_time::Zone::Fixed(time::UtcOffset::UTC),
        None,
        str::to_owned,
    )
}

fn compact_summary_with(
    input: &SummaryInput,
    accounts: &[AccountView],
    sandbox: &std::collections::BTreeMap<agent_core::ids::TaskId, String>,
    zone: agent_core::local_time::Zone,
    git_notice: Option<&str>,
    redact: impl Fn(&str) -> String,
) -> Result<String, SummaryError> {
    match render_command_summary_with_sandbox(input, accounts, sandbox, zone, &redact, git_notice) {
        Ok(text) => Ok(text),
        Err(SummaryError::RequiredFactsTooLarge { .. }) => {
            let mut compact = input.clone();
            for part in &mut compact.unreadable_parts {
                part.reason = short(&redact(&part.reason), 120);
            }
            for anomaly in &mut compact.anomalies {
                anomaly.message = short(&redact(&anomaly.message), 240);
            }
            for git in &mut compact.git {
                git.commits_over_base.clear();
                git.newest_untracked.clear();
            }
            render_command_summary_with_sandbox(&compact, accounts, sandbox, zone, &redact, git_notice)
        }
        Err(error) => Err(error),
    }
}

/// Records readable daemon facts and marks each failed observation in its own section.
async fn observe_daemon(
    collection: &mut collect::Collection,
    home: &Home,
    daemon_log: Option<&std::path::Path>,
    team: &agent_core::state::Team,
    procfs: &std::path::Path,
) {
    match process_facts::observe(home, procfs).await {
        Ok(Some(daemon)) => {
            collection.assessment.daemon = Some(agent_core::diagnostic_assessment::Daemon::Present {
                executable_newer: Some(daemon.disk_newer_than_process),
                version: Some(daemon.version.clone()),
            });
            collection.add_daemon(daemon);
        }
        Ok(None) => {
            collection.assessment.daemon = Some(agent_core::diagnostic_assessment::Daemon::Absent);
            collection.add("daemon-process.txt", b"No process holds the home lock.\n".to_vec());
        }
        Err(error) => collection
            .assessment
            .unreadable
            .push(agent_core::diagnostic_assessment::ReadFailure {
                section: SummarySection::DaemonAndVersions,
                part: "daemon process".to_owned(),
                reason: crate::process::error_chain(&error),
            }),
    }
    match daemon_log::collect(home, daemon_log, team).await {
        Ok(lines) => {
            let text = lines.as_ref().map_or_else(
                || "Daemon log not found.\n".to_owned(),
                |lines| {
                    if lines.is_empty() {
                        String::new()
                    } else {
                        format!("{}\n", lines.join("\n"))
                    }
                },
            );
            collection.add("daemon-log.txt", text.into_bytes());
            collection.summary.daemon_log_lines = lines;
        }
        Err(error) => collection
            .assessment
            .unreadable
            .push(agent_core::diagnostic_assessment::ReadFailure {
                section: SummarySection::DaemonLog,
                part: "daemon log".to_owned(),
                reason: crate::process::error_chain(&error),
            }),
    }
}

/// Records readable bus messages or records an unreadable failure.
async fn observe_bus(collection: &mut collect::Collection, home: &Home, team: &agent_core::state::Team) {
    match bus::collect(home, team, &collection.cut).await {
        Ok(bus) => {
            let text = if bus.artifact_messages.is_empty() {
                String::new()
            } else {
                format!("{}\n", bus.artifact_messages.join("\n"))
            };
            collection.add("bus.txt", text.into_bytes());
            collection.summary.bus_messages = bus.summary_messages;
        }
        Err(error) => collection
            .assessment
            .unreadable
            .push(agent_core::diagnostic_assessment::ReadFailure {
                section: SummarySection::Bus,
                part: "bus messages".to_owned(),
                reason: crate::process::error_chain(&error),
            }),
    }
}

/// Records readable notifications or records an unreadable failure.
async fn observe_notifications(collection: &mut collect::Collection, home: &Home, team: &agent_core::state::Team) {
    let directory = match config::notification_directory(home).await {
        Ok(directory) => directory,
        Err(error) => {
            collection
                .assessment
                .unreadable
                .push(agent_core::diagnostic_assessment::ReadFailure {
                    section: SummarySection::Notifications,
                    part: "notifications configuration".to_owned(),
                    reason: crate::process::error_chain(&error),
                });
            return;
        }
    };
    match notifications::collect(&directory, team).await {
        Ok(notifs) => {
            let text = if notifs.is_empty() {
                String::new()
            } else {
                format!("{}\n", notifs.join("\n\n"))
            };
            collection.add("notifications.txt", text.into_bytes());
            collection.summary.notifications = notifs;
        }
        Err(error) => collection
            .assessment
            .unreadable
            .push(agent_core::diagnostic_assessment::ReadFailure {
                section: SummarySection::Notifications,
                part: "notifications".to_owned(),
                reason: crate::process::error_chain(&error),
            }),
    }
}

/// The parts of the bundle that could not be read, as the summary lists them.
fn unreadable_parts(collection: &collect::Collection) -> Vec<agent_core::debug_summary::UnreadablePartSummary> {
    collection
        .assessment
        .unreadable
        .iter()
        .map(|part| agent_core::debug_summary::UnreadablePartSummary {
            section: part.section,
            name: part.part.clone(),
            reason: part.reason.clone(),
        })
        .collect()
}

/// Appends the daemon-computed facts to the summary: outside call count (when any), `[control]` status,
/// GitHub agent access policy, and per-run cgroup limits status. None carry secret values, so they are added
/// after the summary was budgeted.
fn with_bundle_facts(
    summary: String,
    outside_calls: Option<usize>,
    require_token: Option<bool>,
    live_run_count: usize,
    github_access: Option<&str>,
    run_limits: Option<&str>,
) -> String {
    let summary = match outside_calls {
        Some(count) => format!(
            "{summary}\n- Outside calls of the task: {count} (calls.jsonl, the newest {})\n",
            collect::CALLS_KEPT
        ),
        None => summary,
    };
    let github = github_access.unwrap_or("github: agents unknown (the configuration could not be read)");
    let limits = run_limits.unwrap_or("run limits: unknown (the configuration could not be read)");
    format!(
        "{summary}\n{}\n{github}\n{limits}\n",
        control_line(require_token, live_run_count)
    )
}

/// The summary line about the daemon's control: whether `[control] require_token` is on, and how many run tokens are live.
/// It states a flag and a count only, so no token can be in it.
fn control_line(require_token: Option<bool>, live_run_count: usize) -> String {
    let requirement = match require_token {
        Some(true) => "true",
        Some(false) => "false",
        None => "unknown (the configuration could not be read)",
    };
    format!(
        "- Control: `[control] require_token` is {requirement}; live run tokens: {live_run_count} (their values are never shown)"
    )
}

/// Records readable configuration and redacted secrets, or records an unreadable failure.
async fn observe_config(collection: &mut collect::Collection, home: &Home, secrets: &agent_core::config::Secrets) {
    let secret_names = config::format_secret_names(secrets);
    collection.add("secrets.toml", secret_names.into_bytes());

    let mut secret_keys = Vec::new();
    if secrets.github_token().is_some() {
        secret_keys.push("github_token".to_owned());
    }
    if secrets.github_read_token().is_some() {
        secret_keys.push("github_read_token".to_owned());
    }
    for key in secrets.agent_env().keys() {
        secret_keys.push(format!("agent_env.{key}"));
    }
    for key in secrets.notification_env().keys() {
        secret_keys.push(format!("notification_env.{key}"));
    }
    collection.summary.secret_keys = secret_keys;

    match tokio::fs::read_to_string(home.run_limits_status_file()).await {
        Ok(text) => {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                collection.run_limits = Some(trimmed.to_owned());
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            collection.run_limits = Some(format!(
                "run limits: status cannot be read ({})",
                crate::process::error_chain(&error)
            ));
        }
    }

    match config::collect_config(home).await {
        Ok(text) => {
            collection.add("agents.toml", text.clone().into_bytes());
            let redacted = collection.cut.redact_text(&text);
            collection.summary.configuration = Some(redacted);
            observe_accounts(collection, &text, secrets);
        }
        Err(error) => {
            collection
                .assessment
                .unreadable
                .push(agent_core::diagnostic_assessment::ReadFailure {
                    section: SummarySection::DaemonAndVersions,
                    part: "configuration".to_owned(),
                    reason: crate::process::error_chain(&error),
                });
            // The accounts come from the same file: without it the section must not claim there are none.
            collection
                .assessment
                .unreadable
                .push(agent_core::diagnostic_assessment::ReadFailure {
                    section: SummarySection::Accounts,
                    part: "accounts".to_owned(),
                    reason: crate::process::error_chain(&error),
                });
        }
    }

    match config::collect_rules(home).await {
        Ok(rules) => {
            for (relative, text) in rules.readable {
                collection.add(relative, text.into_bytes());
            }
            for failure in rules.unreadable {
                collection
                    .assessment
                    .unreadable
                    .push(agent_core::diagnostic_assessment::ReadFailure {
                        section: SummarySection::DaemonAndVersions,
                        part: format!("rules configuration {}", failure.relative.display()),
                        reason: crate::process::error_chain(&failure.source),
                    });
            }
        }
        Err(error) => {
            collection
                .assessment
                .unreadable
                .push(agent_core::diagnostic_assessment::ReadFailure {
                    section: SummarySection::DaemonAndVersions,
                    part: "rules configuration".to_owned(),
                    reason: crate::process::error_chain(&error),
                });
        }
    }
}

/// Records the verification policy and accounts in `text`, with variable names; a configuration that does not
/// load is recorded as an unreadable part, since the accounts cannot be told from it.
fn observe_accounts(collection: &mut collect::Collection, text: &str, secrets: &agent_core::config::Secrets) {
    match agent_core::config::Config::from_toml_str(text) {
        Ok(config) => {
            collection.require_token = Some(config.control().require_token());
            collection.github_access = Some(github_access::configured_line(&config, secrets));
            if collection.run_limits.is_none() {
                let limits = config.limits().run_limits();
                collection.run_limits = Some(if limits.is_empty() {
                    "run limits: none".to_owned()
                } else {
                    format!("run limits: {} (status unavailable)", limits.summary())
                });
            }
            collection.accounts = agent_core::account_view::account_views(&config, secrets);
            let verify = config.verify();
            // The census is its own line: the `verify:` line keeps its shape for the tools that read it.
            let census = match verify.census() {
                agent_core::config::Census::Off => "off",
                agent_core::config::Census::Nextest => "nextest",
            };
            let policy = format!(
                "verify: sandbox={} keep_target={}\nverify census: {census}",
                verify.sandbox(),
                verify.keep_target()
            );
            for task in &collection.summary.tasks {
                let status = collection.sandbox.entry(task.id.clone()).or_default();
                if !status.is_empty() {
                    status.push('\n');
                }
                status.push_str(&policy);
            }
        }
        Err(error) => collection
            .assessment
            .unreadable
            .push(agent_core::diagnostic_assessment::ReadFailure {
                section: SummarySection::Accounts,
                part: "accounts".to_owned(),
                reason: crate::process::error_chain(&error),
            }),
    }
}

/// Records machine and resource observations, or records read failures.
async fn observe_machine(
    collection: &mut collect::Collection,
    home: &Home,
    procfs: &std::path::Path,
    temp_dir: &std::path::Path,
) {
    let daemon_pid = collection.summary.daemon.as_ref().map(|d| d.pid);
    let obs = machine::observe(
        home,
        procfs,
        temp_dir,
        daemon_pid,
        &collection.cut,
        collection.assessment.now,
    )
    .await;
    collection.summary.machine = obs.summary;
    collection.assessment.filesystems.extend(obs.filesystems);
    collection.assessment.unreadable.extend(obs.unreadable);
    collection.add("machine.txt", obs.artifact_bytes);
}

/// Machine presentation context captured by the CLI before it starts async workers.
#[derive(Debug, Clone)]
pub struct DebugLocation {
    /// The zone the times a person reads in the debug bundle are written in.
    pub zone: agent_core::local_time::Zone,
    /// Clone from which diagnostics were requested, when known.
    pub checkout: Option<PathBuf>,
}

/// The token of each run whose token file `home` holds, as environment-like pairs whose names end in TOKEN, the suffix
/// the cut keeps. A run's output may print its token while the run goes, so the bundle cuts every live one.
///
/// # Errors
/// [`DebugRuntimeError::RunTokens`] when the token files cannot be read.
fn live_run_tokens(home: &std::path::Path) -> Result<Vec<(std::ffi::OsString, std::ffi::OsString)>, DebugRuntimeError> {
    let stored = crate::control_tokens::stored_run_tokens(home).map_err(DebugRuntimeError::RunTokens)?;
    Ok(stored
        .iter()
        .enumerate()
        .map(|(index, entry)| {
            (
                std::ffi::OsString::from(format!("RUN_{index}_TOKEN")),
                std::ffi::OsString::from(entry.token().expose()),
            )
        })
        .collect())
}
