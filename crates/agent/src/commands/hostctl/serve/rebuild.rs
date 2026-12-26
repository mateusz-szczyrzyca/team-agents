//! `rebuild`: brings the clone up to `origin/main`, builds the image, tags it `latest` (the old one `previous`), restarts
//! the daemon on it and prunes the old `main-*` images. Every program runs with fixed arguments; the configuration is
//! the only source of values, and the requester is text for the log and the notice only.

use std::io;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Output, Stdio};
use std::time::{Duration, Instant};

use agent_core::hostctl::{HostConfig, HostOutcome, HostReply, HostRequest, HostVerb, RestartMode};
use tokio::process::Command as ProcessCommand;

use super::restart::{self, Asked, CLIENT_MARGIN, Stop};
use super::{self as serve, Carried, RestartNotice, Service};
use agent_runtime::process::error_chain;

use crate::commands::hostctl::HostctlError;
use crate::commands::hostctl::notify;

/// The version control program that updates the clone.
const GIT: &str = "git";

/// The container tool that tags, lists and removes images.
const PODMAN: &str = "podman";

/// The bound of each git and podman call: a call that does not end is stopped, and the rebuild fails naming it.
const COMMAND_WITHIN: Duration = Duration::from_secs(120);

/// The bound of the build command, which compiles the whole workspace before it makes the image.
const BUILD_WITHIN: Duration = Duration::from_hours(2);

/// How long a rebuild that waits for the blockers goes between two asks of origin about `main`.
const MAIN_POLL: Duration = Duration::from_secs(60);

/// How many `main-*` images stay after a prune, the newest ones; `latest` and `previous` are never pruned.
const KEEP_MAIN_IMAGES: usize = 2;

/// How many characters of the commit's sha name its image: `main-<sha>`.
const SHORT_SHA_CHARS: usize = 12;

/// The prefix of the tags that a build gives its image: `main-<short sha>`.
const MAIN_TAG_PREFIX: &str = "main-";

/// The ref of `origin` that a rebuild brings the clone up to.
const ORIGIN_MAIN: &str = "origin/main";

/// How many passes a rebuild makes at most: the first one, and a new one each time origin/main moves while the restart
/// waits. The service holds its one slot for all of them, so the number is bounded.
const MAX_PASSES: u32 = 3;

/// Whether a rebuild that has made `passes` passes may start over once more, with the newer commit of origin/main.
fn may_start_over(passes: u32) -> bool {
    passes < MAX_PASSES
}

/// What `rebuild` keeps for itself: the clone it updates, the image it tags, and the build command it runs in the clone.
pub(super) struct Settings {
    /// The clone that is updated and built in; it must be clean.
    clone: PathBuf,
    /// The image name; the build makes `<image>:main-<sha>`.
    image: String,
    /// The build command, with its arguments; never empty, as the configuration checks.
    build: Vec<String>,
}

impl Settings {
    /// The settings of `config`.
    pub(super) fn from_config(config: &HostConfig) -> Self {
        Self {
            clone: config.clone_path().to_owned(),
            image: config.image().to_owned(),
            build: config.build().to_vec(),
        }
    }
}

/// Why a step of a rebuild failed: a program that could not run, did not end in time, or ended unsuccessfully.
#[derive(Debug, thiserror::Error)]
pub(super) enum RebuildError {
    /// The program of a step cannot be started.
    #[error("cannot start {step}")]
    Spawn {
        /// The step that could not start, for the human to read.
        step: String,
        /// What the operating system said.
        #[source]
        source: io::Error,
    },
    /// The program of a step did not end within its bound; it is stopped.
    #[error("{step} did not end within {seconds} seconds")]
    Hung {
        /// The step that did not end.
        step: String,
        /// The bound in seconds.
        seconds: u64,
    },
    /// The program of a step ended unsuccessfully.
    #[error("{step} ended with {status}: {stderr}")]
    Ended {
        /// The step that failed.
        step: String,
        /// How the program ended.
        status: ExitStatus,
        /// What the program wrote to its standard error.
        stderr: String,
    },
    /// The build command is missing; the configuration refuses that, so this is a guard for a broken caller.
    #[error("the build command names no program")]
    NoBuildCommand,
    /// A directory of the clone cannot be read, so the hooks that git would run are not known.
    #[error("cannot read {path:?}")]
    Read {
        /// The directory that could not be read.
        path: std::path::PathBuf,
        /// What the operating system said.
        #[source]
        source: io::Error,
    },
    /// An image's creation time is not a number of seconds, so the images cannot be ordered.
    #[error("the creation time of {reference} is not a number of seconds: {value:?}")]
    CreatedTime {
        /// The image whose creation time was read.
        reference: String,
        /// The text podman printed.
        value: String,
        /// Why the text is not a number.
        #[source]
        source: std::num::ParseIntError,
    },
}

/// Why a rebuild stops: a refusal for now (the clone is dirty, it cannot be fast-forwarded, the restart is refused), or a
/// failure.
enum Halt {
    /// The rebuild is not carried out now; the text says why.
    Refused(String),
    /// A step failed.
    Failed(RebuildError),
    /// The restart that ends the rebuild stopped; its own refusal or failure.
    Restart(Stop),
}

impl From<RebuildError> for Halt {
    fn from(error: RebuildError) -> Self {
        Self::Failed(error)
    }
}

/// Runs a prepared program for `step` within `within`, and gives its standard output without the final newline. A
/// program that ends unsuccessfully is an error with its standard error.
async fn run(step: &str, command: ProcessCommand, within: Duration) -> Result<String, RebuildError> {
    let output = run_output(step, command, within).await?;
    if !output.status.success() {
        return Err(RebuildError::Ended {
            step: step.to_owned(),
            status: output.status,
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim_end().to_owned())
}

/// Runs a prepared program for `step` within `within` and gives its output whatever its status: the caller reads the
/// status. The program is stopped when the bound ends.
async fn run_output(step: &str, mut command: ProcessCommand, within: Duration) -> Result<Output, RebuildError> {
    command.stdin(Stdio::null()).kill_on_drop(true);
    // Dropping the timed-out future kills the program, so a stuck call does not outlive the bound.
    match tokio::time::timeout(within, command.output()).await {
        Ok(result) => result.map_err(|source| RebuildError::Spawn {
            step: step.to_owned(),
            source,
        }),
        Err(_elapsed) => Err(RebuildError::Hung {
            step: step.to_owned(),
            seconds: within.as_secs(),
        }),
    }
}

/// A git call in the clone at `clone`, with fixed arguments. The clone is writable by the container, so its own
/// configuration is not trusted: no hook and no fsmonitor of the clone runs (`hooksPath` and `fsmonitor` are fixed
/// by `-c`, which beats the repository's configuration), the system and the user configuration are not read, and
/// `ssh` is the only transport command, whatever `core.sshCommand` of the clone says.
fn git(clone: &Path, arguments: &[&str]) -> ProcessCommand {
    let mut command = ProcessCommand::new(GIT);
    command
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "diff.external=",
            "-c",
            "protocol.ext.allow=never",
        ])
        .arg("-C")
        .arg(clone)
        .args(arguments)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_SSH_COMMAND", "ssh");
    command
}

/// A podman call with fixed arguments.
fn podman(arguments: &[&str]) -> ProcessCommand {
    let mut command = ProcessCommand::new(PODMAN);
    command.args(arguments);
    command
}

/// The short sha that names the image of a commit.
fn short_sha(sha: &str) -> String {
    sha.chars().take(SHORT_SHA_CHARS).collect()
}

/// The reference of the image that a build of `short` makes: `<image>:main-<short>`.
fn main_reference(image: &str, short: &str) -> String {
    format!("{image}:{MAIN_TAG_PREFIX}{short}")
}

/// Brings the clone up to `origin/main`: refuses a clone with changes, fetches, fast-forwards, and gives the commit it
/// stands on.
///
/// # Errors
/// [`Halt::Refused`] when the clone has changes or cannot be fast-forwarded, [`Halt::Failed`] when a git call fails.
async fn update_clone(clone: &Path) -> Result<String, Halt> {
    check_clone_is_trusted(clone).await?;
    run(
        "git fetch origin",
        git(clone, &["fetch", "--quiet", "origin"]),
        COMMAND_WITHIN,
    )
    .await?;
    // A clone that has diverged from origin/main is not a failure of the service: the human decides what to do with it.
    if let Err(error) = run(
        "git merge --ff-only origin/main",
        git(clone, &["merge", "--ff-only", "--quiet", ORIGIN_MAIN]),
        COMMAND_WITHIN,
    )
    .await
    {
        return Err(merge_halt(clone, error));
    }
    Ok(run("git rev-parse HEAD", git(clone, &["rev-parse", "HEAD"]), COMMAND_WITHIN).await?)
}

/// Settings a clone may keep: its remote, its branches and the format keys git writes itself. Any other setting can run a
/// command or redirect git (`core.fsmonitor`, `core.sshCommand`, `url.*.insteadOf`, `include.path`, ...) as the human, so
/// such a clone is refused rather than trusted.
fn trusted_config_key(key: &str) -> bool {
    const FIXED: [&str; 9] = [
        "core.repositoryformatversion",
        "core.filemode",
        "core.bare",
        "core.logallrefupdates",
        "core.ignorecase",
        "core.precomposeunicode",
        "core.symlinks",
        "remote.origin.url",
        "remote.origin.fetch",
    ];
    FIXED.contains(&key)
        || key
            .strip_prefix("branch.")
            .and_then(|rest| rest.rsplit_once('.'))
            .is_some_and(|(_, last)| matches!(last, "remote" | "merge" | "rebase" | "pushremote"))
}

/// The active hooks of a git hooks directory: every entry that is not a `*.sample` file, which git never runs.
///
/// # Errors
/// [`Halt::Failed`] when the directory cannot be read; a directory that does not exist has no hooks.
fn active_hooks(dir: &Path) -> Result<Vec<String>, Halt> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(source) => {
            return Err(Halt::Failed(RebuildError::Read {
                path: dir.to_owned(),
                source,
            }));
        }
    };
    let mut active = Vec::new();
    for entry in entries {
        let name = entry
            .map_err(|source| {
                Halt::Failed(RebuildError::Read {
                    path: dir.to_owned(),
                    source,
                })
            })?
            .file_name();
        let name = name.to_string_lossy().into_owned();
        if !name.ends_with(".sample") {
            active.push(name);
        }
    }
    Ok(active)
}

/// Refuses a clone that the human's git would act on in a way rebuild does not trust: a setting outside
/// [`trusted_config_key`], an active hook, a file that is untracked or ignored (a build reads `GNUmakefile` before
/// `Makefile`, and an excluded file is not in `git status`), or an entry marked skip-worktree or assume-unchanged.
///
/// # Errors
/// [`Halt::Refused`] with the reason when the clone is not trusted, [`Halt::Failed`] when a check cannot run.
async fn check_clone_is_trusted(clone: &Path) -> Result<(), Halt> {
    let settings = run(
        "git config --list",
        git(clone, &["config", "--local", "--name-only", "--list"]),
        COMMAND_WITHIN,
    )
    .await?;
    if let Some(key) = settings.lines().find(|key| !trusted_config_key(key)) {
        return Err(refused_clone(
            clone,
            &format!("has the setting `{key}`, which rebuild does not trust"),
        ));
    }
    // `--git-path hooks` would answer with core.hooksPath, which this call fixes to /dev/null: the git directory is asked.
    let git_dir = run(
        "git rev-parse --absolute-git-dir",
        git(clone, &["rev-parse", "--absolute-git-dir"]),
        COMMAND_WITHIN,
    )
    .await?;
    if let Some(hook) = active_hooks(&Path::new(&git_dir).join("hooks"))?.first() {
        return Err(refused_clone(
            clone,
            &format!("has the hook `{hook}`, which rebuild does not run"),
        ));
    }
    let changes = run(
        "git status",
        git(clone, &["status", "--porcelain", "--ignored"]),
        COMMAND_WITHIN,
    )
    .await?;
    if !changes.is_empty() {
        return Err(refused_clone(
            clone,
            "has changes that are not committed, or untracked or ignored files",
        ));
    }
    let index = run("git ls-files", git(clone, &["ls-files", "-v"]), COMMAND_WITHIN).await?;
    if index.lines().any(|line| !line.starts_with('H')) {
        return Err(refused_clone(
            clone,
            "has entries marked skip-worktree or assume-unchanged",
        ));
    }
    Ok(())
}

/// The refusal of a clone, with the reason and what to do: the clone is named so the human can find it.
fn refused_clone(clone: &Path, reason: &str) -> Halt {
    Halt::Refused(format!(
        "refused: the clone {} {reason}; commit or remove them, or use a clone the container cannot write, then ask again",
        clone.display()
    ))
}

/// What a failed fast-forward means: the clone is refused, with the reason, when git ends unsuccessfully; a git that cannot
/// start or does not end is a failure of the rebuild.
fn merge_halt(clone: &Path, error: RebuildError) -> Halt {
    match error {
        error @ RebuildError::Ended { .. } => Halt::Refused(format!(
            "refused: the clone {} cannot be fast-forwarded to origin/main: {error}",
            clone.display()
        )),
        error => Halt::Failed(error),
    }
}

/// Runs the build command in the clone with `IMAGE` set to the image of `short`.
///
/// # Errors
/// [`Halt::Failed`] when the build command cannot run, does not end in time, or ends unsuccessfully.
async fn build(settings: &Settings, short: &str) -> Result<(), Halt> {
    let Some((program, arguments)) = settings.build.split_first() else {
        return Err(Halt::Failed(RebuildError::NoBuildCommand));
    };
    let mut command = ProcessCommand::new(program);
    command
        .args(arguments)
        .current_dir(&settings.clone)
        .env("IMAGE", main_reference(&settings.image, short));
    run("the build command", command, BUILD_WITHIN).await?;
    Ok(())
}

/// Whether the image `reference` exists: podman answers 0 for an image it has and 1 for one it does not.
///
/// # Errors
/// [`RebuildError::Ended`] when podman answers with another status, [`RebuildError::Spawn`] or
/// [`RebuildError::Hung`] when it cannot be asked.
async fn image_exists(reference: &str) -> Result<bool, RebuildError> {
    let output = run_output(
        "podman image exists",
        podman(&["image", "exists", reference]),
        COMMAND_WITHIN,
    )
    .await?;
    match output.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(RebuildError::Ended {
            step: "podman image exists".to_owned(),
            status: output.status,
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        }),
    }
}

/// Which pass of a rebuild is tagging: the first pass moves `latest` to `previous`; a pass after a start-over only moves
/// `latest`, since the image it would move to `previous` is the one the first pass built and never ran.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pass {
    /// The first pass of a rebuild.
    First,
    /// A pass that starts over because origin/main moved.
    AfterStartOver,
}

/// Tags the image of `short` as `latest`; on the first pass, the image `latest` was becomes `previous` when there was one.
///
/// # Errors
/// [`Halt::Failed`] when podman cannot be asked or a tag cannot be made.
async fn tag(settings: &Settings, short: &str, pass: Pass) -> Result<(), Halt> {
    let latest = format!("{}:latest", settings.image);
    if pass == Pass::First && image_exists(&latest).await? {
        let previous = format!("{}:previous", settings.image);
        run(
            "podman tag latest as previous",
            podman(&["tag", &latest, &previous]),
            COMMAND_WITHIN,
        )
        .await?;
    }
    let built = main_reference(&settings.image, short);
    run(
        "podman tag the new image as latest",
        podman(&["tag", &built, &latest]),
        COMMAND_WITHIN,
    )
    .await?;
    Ok(())
}

/// Removes the `main-*` images beyond the newest [`KEEP_MAIN_IMAGES`], oldest first. Gives the references that could
/// not be removed with the reason; a removal that fails does not stop the others.
///
/// # Errors
/// [`RebuildError`] when the images cannot be listed or ordered.
async fn prune_images(settings: &Settings) -> Result<Vec<String>, RebuildError> {
    let listed = run(
        "podman images",
        podman(&["images", "--format", "{{.Tag}}", &settings.image]),
        COMMAND_WITHIN,
    )
    .await?;
    let mut dated = Vec::new();
    for tag in listed.lines().filter(|tag| tag.starts_with(MAIN_TAG_PREFIX)) {
        let reference = format!("{}:{tag}", settings.image);
        let value = run(
            "podman image inspect",
            podman(&["image", "inspect", "--format", "{{.Created.Unix}}", &reference]),
            COMMAND_WITHIN,
        )
        .await?;
        let created = value
            .trim()
            .parse::<i64>()
            .map_err(|source| RebuildError::CreatedTime {
                reference: reference.clone(),
                value: value.clone(),
                source,
            })?;
        dated.push((created, reference));
    }
    dated.sort();
    let excess = dated.len().saturating_sub(KEEP_MAIN_IMAGES);
    let mut failed = Vec::new();
    for (_created, reference) in dated.into_iter().take(excess) {
        if let Err(error) = run("podman rmi", podman(&["rmi", &reference]), COMMAND_WITHIN).await {
            failed.push(format!("{reference}: {error}"));
        }
    }
    Ok(failed)
}

/// Prunes the old images and says what came of it. A prune that fails is logged and reported in the reply, and the
/// rebuild stands: the new image is in place already.
async fn prune(settings: &Settings) -> String {
    match prune_images(settings).await {
        Ok(failed) if failed.is_empty() => "old images pruned".to_owned(),
        Ok(failed) => format!("could not remove some old images: {}", failed.join("; ")),
        Err(error) => {
            tracing::warn!(
                error = %error_chain(&error),
                "cannot prune the old images after a rebuild"
            );
            format!("the old images were not pruned: {error}")
        }
    }
}

/// Watches whether `origin/main` moved while a rebuild waits for the blockers: it asks origin once a minute, and says
/// so when `main` is not the commit the rebuild stands on.
pub(super) struct MainWatch {
    /// The clone whose `origin/main` is asked.
    clone: PathBuf,
    /// The commit the rebuild stands on.
    target: String,
    /// The instant from which origin is asked again.
    next_ask: Instant,
}

impl MainWatch {
    /// A watch on `clone` for a rebuild of `target`; the first ask comes after [`MAIN_POLL`].
    pub(super) fn new(clone: PathBuf, target: String) -> Self {
        Self {
            clone,
            target,
            next_ask: Instant::now() + MAIN_POLL,
        }
    }

    /// Whether `origin/main` is no longer the commit of the rebuild. Asks origin only when a minute has passed since the
    /// last ask. A failed ask is logged and counts as not moved: the rebuild goes on, and the next ask comes a minute later.
    pub(super) async fn moved(&mut self) -> bool {
        if Instant::now() < self.next_ask {
            return false;
        }
        self.next_ask = Instant::now() + MAIN_POLL;
        if let Err(error) = run(
            "git fetch origin",
            git(&self.clone, &["fetch", "--quiet", "origin"]),
            COMMAND_WITHIN,
        )
        .await
        {
            tracing::warn!(error = %error_chain(&error), "cannot ask origin whether main moved");
            return false;
        }
        match run(
            "git rev-parse origin/main",
            git(&self.clone, &["rev-parse", ORIGIN_MAIN]),
            COMMAND_WITHIN,
        )
        .await
        {
            Ok(head) => head != self.target,
            Err(error) => {
                tracing::warn!(error = %error_chain(&error), "cannot read origin/main after a fetch");
                false
            }
        }
    }
}

/// Updates the clone, builds, tags, and restarts the daemon on the image; starts over when `origin/main` moves while the
/// restart waits. Gives the text of the reply when the restart is done.
///
/// # Errors
/// [`Halt`] for a refusal, a failed step or a restart that stops.
async fn rebuild_in_order(settings: &Settings, service: &Service) -> Result<String, Halt> {
    let mut pass = Pass::First;
    let mut passes = 0_u32;
    loop {
        passes = passes.saturating_add(1);
        let target = update_clone(&settings.clone).await?;
        let short = short_sha(&target);
        build(settings, &short).await?;
        tag(settings, &short, pass).await?;
        let mut watch = MainWatch::new(settings.clone.clone(), target);
        match restart::restart_in_order(RestartMode::Wait, service, Some(&mut watch)).await {
            Ok(restarted) => {
                let pruned = prune(settings).await;
                return Ok(format!(
                    "built {}; {restarted}; {pruned}",
                    main_reference(&settings.image, &short)
                ));
            }
            // origin/main moved: the loop starts over with the newer commit.
            Err(Stop::Moved) if may_start_over(passes) => pass = Pass::AfterStartOver,
            Err(Stop::Moved) => {
                return Err(Halt::Refused(format!(
                    "refused: origin/main moved while the rebuild waited, {passes} times; ask again when main is quiet"
                )));
            }
            Err(stop) => return Err(Halt::Restart(stop)),
        }
    }
}

/// The reply of a rebuild that stopped.
fn halt_reply(halt: Halt) -> HostReply {
    match halt {
        Halt::Refused(text) | Halt::Restart(Stop::Refused(text)) => HostReply {
            outcome: HostOutcome::Refused,
            text,
        },
        Halt::Failed(error) => serve::failure(&error),
        Halt::Restart(Stop::Failed(error)) => serve::failure(&error),
        // A rebuild starts over when origin/main moves, so the stop never leaves the loop.
        Halt::Restart(Stop::Moved) => HostReply {
            outcome: HostOutcome::Failed,
            text: "failed: origin/main moved while the rebuild waited and the rebuild did not start over".to_owned(),
        },
    }
}

/// Carries out a rebuild asked by `from`: admits it by the hourly limit of the restarts, logs it when admitted (and again
/// when it does not end done), and notifies the human with how it ended.
pub(super) async fn carry_out(from: &str, service: &Service) -> Carried {
    if !service.restart.has_room(Instant::now()) {
        let reply = HostReply {
            outcome: HostOutcome::Refused,
            text: service.restart.refusal_text(),
        };
        restart::notify_human(Asked::Rebuild, from, &reply, RestartNotice::Refusal, service).await;
        return Carried::unlogged(reply);
    }
    // The first line means admitted, as a restart's does; a second line gives the real outcome when it is not done.
    if let Err(error) = service.record(HostVerb::Rebuild.name(), from, HostOutcome::Done).await {
        return Carried::unlogged(serve::failure(&error));
    }
    let reply = match rebuild_in_order(&service.rebuild, service).await {
        Ok(text) => HostReply {
            outcome: HostOutcome::Done,
            text,
        },
        Err(halt) => halt_reply(halt),
    };
    if reply.outcome != HostOutcome::Done
        && let Err(log_error) = service.record(HostVerb::Rebuild.name(), from, reply.outcome).await
    {
        tracing::warn!(
            error = %error_chain(&log_error),
            "cannot log the outcome of a rebuild after its line"
        );
    }
    let notice = match reply.outcome {
        HostOutcome::Refused => RestartNotice::Refusal,
        HostOutcome::Done | HostOutcome::Failed => RestartNotice::Outcome,
    };
    restart::notify_human(Asked::Rebuild, from, &reply, notice, service).await;
    Carried::logged(reply)
}

/// Sends a rebuild to the service at `socket`, writes its answer to `out` and gives the exit status it earns. The answer
/// may take as long as the build, the configured wait for the blockers, and the restart take.
///
/// # Errors
/// [`HostctlError::Notify`] when the request cannot be sent or no reply comes, [`HostctlError::Output`] when the answer
/// cannot be written.
pub(in crate::commands::hostctl) async fn send(
    socket: &Path,
    wait_minutes: u32,
    out: &mut impl std::io::Write,
) -> Result<std::process::ExitCode, HostctlError> {
    let request = HostRequest::Rebuild {
        from: "agent hostctl rebuild".to_owned(),
    };
    let answer_within = BUILD_WITHIN + Duration::from_secs(60 * u64::from(wait_minutes)) + CLIENT_MARGIN;
    notify::send_request(socket, &request, out, answer_within).await
}

#[cfg(test)]
mod tests;
