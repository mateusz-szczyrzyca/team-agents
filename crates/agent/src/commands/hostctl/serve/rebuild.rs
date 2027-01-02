//! `rebuild`: fetches `main` of the pinned origin into a private mirror, builds the image from an export of that commit,
//! tags it `latest` (the old one `previous`), restarts the daemon on it and prunes the old `main-*` images. The clone
//! of the human is never read or written: a clone the container can write must not reach a program of the host. Every
//! program runs with fixed arguments; the configuration is the only source of values, and the requester is text for the
//! log and the notice only.

use std::ffi::{OsStr, OsString};
use std::future::Future;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command as StdCommand, ExitStatus, Output, Stdio};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use agent_core::hostctl::{HostConfig, HostOutcome, HostReply, HostRequest, HostVerb, RestartMode};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, Command as ProcessCommand};

use super::restart::{self, Asked, CLIENT_MARGIN, MainMoved, Stop};
use super::{self as serve, Carried, RestartNotice, Service};
use agent_runtime::process::error_chain;

use crate::commands::hostctl::HostctlError;
use crate::commands::hostctl::notify;

/// The version control program that fetches the pinned origin and exports its commits.
const GIT: &str = "git";

/// The container tool that tags, lists and removes images.
const PODMAN: &str = "podman";

/// The archiver that unpacks the export of a commit.
const TAR: &str = "tar";

/// The program that runs a build step as a transient systemd user unit.
const SYSTEMD_RUN: &str = "systemd-run";

/// The unit of the host helper service. A build unit is `PartOf` it, so systemd stops the build when the service stops
/// or restarts, which a dropped request cannot do.
const HOSTCTL_UNIT: &str = "agent-hostctl.service";

/// The program that stops a transient systemd user unit.
const SYSTEMCTL: &str = "systemctl";

/// The bound of each git, tar and podman call: a call that does not end is stopped, and the rebuild fails naming it.
const COMMAND_WITHIN: Duration = Duration::from_secs(120);

/// The bound of the build command, which compiles the whole workspace before it makes the image.
const BUILD_WITHIN: Duration = Duration::from_hours(2);

/// How long a rebuild that waits for the blockers goes between two fetches of origin's `main`.
const MAIN_POLL: Duration = Duration::from_secs(60);

/// How many `main-*` images stay after a prune, the newest ones; `latest` and `previous` are never pruned.
const KEEP_MAIN_IMAGES: usize = 2;

/// How many characters of the commit's sha name its image: `main-<sha>`.
const SHORT_SHA_CHARS: usize = 12;

/// The prefix of the tags that a build gives its image: `main-<short sha>`.
const MAIN_TAG_PREFIX: &str = "main-";

/// The ref of the mirror that holds `main` of the pinned origin, as the last fetch left it.
const MIRROR_MAIN: &str = "refs/hostctl/main";

/// The name of the bare mirror of the pinned origin, inside the state directory.
const MIRROR_NAME: &str = "origin.git";

/// The name of the state directory of the service, inside `$XDG_STATE_HOME` or `$HOME/.local/state`.
const STATE_DIR_NAME: &str = "team-agents-hostctl";

/// The name of the directory a build runs in: a fresh export of the commit it builds, removed after the build.
const EXPORT_NAME: &str = "build";

/// The name of the tar file that `git archive` writes before tar unpacks it into the export.
const ARCHIVE_NAME: &str = "build.tar";

/// The mode of the state directory, its mirror and its export: only the owner may enter them.
const PRIVATE_DIR_MODE: u32 = 0o700;

/// How many passes a rebuild makes at most: the first one, and a new one each time origin/main moves while the restart
/// waits. The service holds its one slot for all of them, so the number is bounded.
const MAX_PASSES: u32 = 3;

/// Whether a rebuild that has made `passes` passes may start over once more, with the newer commit of origin/main.
fn may_start_over(passes: u32) -> bool {
    passes < MAX_PASSES
}

/// What `rebuild` keeps for itself: the origin it fetches `main` from, the image it tags, and the build command it runs in
/// the export.
pub(super) struct Settings {
    /// The git URL or path of the pinned origin; `None` when `hostctl.toml` names none, and then a rebuild is refused.
    origin: Option<String>,
    /// The image name; the build makes `<image>:main-<sha>`.
    image: String,
    /// The build command, with its arguments; never empty, as the configuration checks.
    build: Vec<String>,
}

impl Settings {
    /// The settings of `config`.
    pub(super) fn from_config(config: &HostConfig) -> Self {
        Self {
            origin: config.origin().map(str::to_owned),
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
    /// The program of a step could not be waited for, or its output could not be read.
    #[error("cannot wait for {step} or read its output")]
    Wait {
        /// The step whose program failed while it ran.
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
    /// Neither `XDG_STATE_HOME` nor `HOME` gives a directory for the state of the service.
    #[error("neither XDG_STATE_HOME nor HOME is set to a directory for the state of the service")]
    NoStateDir,
    /// A directory of the state of the service cannot be made private.
    #[error("cannot prepare the directory {path:?}")]
    Prepare {
        /// The directory that could not be made.
        path: PathBuf,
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

/// Why a rebuild stops: a refusal for now (no origin is named, the restart is refused), or a failure.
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
    checked_output(step, &run_output(step, command, within).await?)
}

/// Gives the standard output of a finished step without the final newline, or the error of a step that ended
/// unsuccessfully with its standard error.
fn checked_output(step: &str, output: &Output) -> Result<String, RebuildError> {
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
/// status. When the bound ends, the program is killed when its handle is dropped; the processes it started are not
/// stopped here.
async fn run_output(step: &str, mut command: ProcessCommand, within: Duration) -> Result<Output, RebuildError> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = command.spawn().map_err(|source| RebuildError::Spawn {
        step: step.to_owned(),
        source,
    })?;
    match tokio::time::timeout(within, collect(&mut child)).await {
        Ok(Ok((status, stdout, stderr))) => Ok(Output { status, stdout, stderr }),
        Ok(Err(source)) => Err(RebuildError::Wait {
            step: step.to_owned(),
            source,
        }),
        Err(_elapsed) => Err(RebuildError::Hung {
            step: step.to_owned(),
            seconds: within.as_secs(),
        }),
    }
}

/// The name of the systemd user unit that runs the build of the commit `short` in the daemon with process id `pid`.
/// Builds are serial, so the unit of one build is gone before the next starts; the process id keeps two daemons apart.
fn build_unit_name(pid: u32, short: &str) -> String {
    format!("team-agents-rebuild-{pid}-{short}")
}

/// How long the stop of a cancelled build unit may run: `drop` cannot await it, so a stop still running then is killed.
const DROP_STOP_WITHIN: Duration = Duration::from_secs(5);

/// How often `drop` looks at a stop that it waits for.
const DROP_POLL: Duration = Duration::from_millis(50);

/// The stop of a build unit whose stop failed: the unit may still run, so no rebuild starts until a stop of it is
/// confirmed. The record holds the stop command itself (program first, then its arguments), so the next rebuild runs
/// the same stop again.
#[derive(Debug, Default)]
pub(super) struct StuckUnit {
    /// The stop that failed, `None` when none failed or the last one was confirmed.
    stop: Mutex<Option<Vec<OsString>>>,
}

impl StuckUnit {
    /// Records `stop` as a stop that failed: the unit it stops may still run.
    pub(super) fn record(&self, stop: Vec<OsString>) {
        *self.stop.lock().unwrap_or_else(PoisonError::into_inner) = Some(stop);
    }

    /// The stop that failed and is not confirmed yet, `None` when there is none.
    pub(super) fn recorded(&self) -> Option<Vec<OsString>> {
        self.stop.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Forgets the recorded stop, once it is confirmed.
    pub(super) fn clear(&self) {
        *self.stop.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }
}

/// Runs the recorded stop again, and forgets it when the stop is confirmed; a stop that fails stays recorded.
///
/// # Errors
/// [`RebuildError`] when the stop fails or does not end in time.
pub(super) async fn release_stuck(stuck: &StuckUnit) -> Result<(), RebuildError> {
    let Some(stop) = stuck.recorded() else {
        return Ok(());
    };
    // A recorded stop always has a program: `argv_of` takes it from a command. An empty record has nothing to run.
    let Some((program, arguments)) = stop.split_first() else {
        stuck.clear();
        return Ok(());
    };
    let mut command = ProcessCommand::new(program);
    command.args(arguments);
    run("systemctl --user stop", command, COMMAND_WITHIN).await?;
    stuck.clear();
    Ok(())
}

/// The program and arguments of `command`, the program first: the form in which a stop that failed is recorded.
fn argv_of(command: &StdCommand) -> Vec<OsString> {
    std::iter::once(command.get_program())
        .chain(command.get_args())
        .map(OsStr::to_owned)
        .collect()
}

/// The stop of a build unit that its step has not seen end: dropped while still armed, it stops the unit.
///
/// A cancelled request drops the step's future, and with it only the `systemd-run` client, which `kill_on_drop` ends:
/// the unit would go on alone and keep the build lock. Drop cannot await, so the stop runs as a short synchronous
/// command there; its failure is logged, because nothing can return it from `drop`.
struct UnitStop<'stuck> {
    /// The stop command; `None` once the step has disarmed the guard or taken the command for a timed-out stop.
    command: Option<StdCommand>,
    /// Where a stop that fails is recorded, so that no rebuild starts while the unit may still run.
    stuck: &'stuck StuckUnit,
}

impl<'stuck> UnitStop<'stuck> {
    /// Arms the guard with `command`, the `systemctl --user stop` of the unit, recording a failed stop in `stuck`.
    fn armed(command: StdCommand, stuck: &'stuck StuckUnit) -> Self {
        Self {
            command: Some(command),
            stuck,
        }
    }

    /// Disarms the guard: the unit has ended, so there is nothing to stop.
    fn disarm(&mut self) {
        self.command = None;
    }

    /// Takes the stop command out of the guard, so the caller runs it and the drop does not run it again.
    fn take(&mut self) -> Option<StdCommand> {
        self.command.take()
    }
}

impl Drop for UnitStop<'_> {
    /// Stops the unit if the guard is still armed; a stop that fails, cannot start or does not end in time is logged
    /// and recorded as stuck.
    fn drop(&mut self) {
        let Some(command) = self.command.take() else {
            return;
        };
        let stop = argv_of(&command);
        match run_bounded(command, DROP_STOP_WITHIN) {
            Ok(Some(output)) if output.status.success() => {}
            // The stderr is only written to the log, so a lossy conversion loses nothing that is acted on.
            Ok(Some(output)) => {
                self.stuck.record(stop);
                tracing::warn!(
                    status = %output.status,
                    stderr = %String::from_utf8_lossy(&output.stderr),
                    "cannot stop the build unit of a cancelled request"
                );
            }
            Ok(None) => {
                self.stuck.record(stop);
                tracing::warn!(
                    within_seconds = DROP_STOP_WITHIN.as_secs(),
                    "the stop of the build unit of a cancelled request did not end in time and was killed"
                );
            }
            Err(source) => {
                self.stuck.record(stop);
                tracing::warn!(
                    error = %error_chain(&source),
                    "cannot run the stop of the build unit of a cancelled request"
                );
            }
        }
    }
}

/// Runs `command` to its end, or kills it once `within` has passed, and gives its output; `None` when it was killed.
/// Only `drop` uses it: a drop cannot await, so it polls, and the bound keeps the wait short.
///
/// # Errors
/// [`io::Error`] when the command cannot start, or its status cannot be read or killed.
fn run_bounded(mut command: StdCommand, within: Duration) -> io::Result<Option<Output>> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut child = command.spawn()?;
    let deadline = Instant::now() + within;
    while child.try_wait()?.is_none() {
        if Instant::now() >= deadline {
            child.kill()?;
            child.wait()?;
            return Ok(None);
        }
        std::thread::sleep(DROP_POLL);
    }
    child.wait_with_output().map(Some)
}

/// [`run_build_unit`] for the tests of this module, which keep no record of a stop that failed.
#[cfg(test)]
async fn run_unit(
    step: &str,
    command: ProcessCommand,
    unit_stop: ProcessCommand,
    within: Duration,
) -> Result<Output, RebuildError> {
    run_build_unit(step, command, unit_stop, within, &StuckUnit::default()).await
}

/// Runs the program of a build step as the transient systemd user unit of `command`, within `within`. When the bound
/// ends, `unit_stop` stops the unit, and with it every process the unit holds, before the step is reported as hung: the
/// unit is what bounds the processes of a build, not the child that starts it. A failed stop is returned, so the
/// caller does not go on while the build may still run.
///
/// # Errors
/// [`RebuildError::Spawn`], [`RebuildError::Wait`] and [`RebuildError::Hung`] as for a plain run, and the error of
/// `unit_stop` when the unit cannot be stopped.
async fn run_build_unit(
    step: &str,
    mut command: ProcessCommand,
    unit_stop: ProcessCommand,
    within: Duration,
    stuck: &StuckUnit,
) -> Result<Output, RebuildError> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = command.spawn().map_err(|source| RebuildError::Spawn {
        step: step.to_owned(),
        source,
    })?;
    // Armed until the unit has ended: a step that is cancelled before then stops the unit when it is dropped.
    let mut guard = UnitStop::armed(unit_stop.into_std(), stuck);
    match tokio::time::timeout(within, collect(&mut child)).await {
        Ok(Ok((status, stdout, stderr))) => {
            guard.disarm();
            Ok(Output { status, stdout, stderr })
        }
        Ok(Err(source)) => Err(RebuildError::Wait {
            step: step.to_owned(),
            source,
        }),
        Err(_elapsed) => {
            // Only the timeout takes the stop out of the guard: it runs here, where its failure can be returned.
            if let Some(stop_command) = guard.take() {
                let failed_stop = argv_of(&stop_command);
                if let Err(error) = run(
                    "systemctl --user stop",
                    ProcessCommand::from(stop_command),
                    COMMAND_WITHIN,
                )
                .await
                {
                    // The unit may still run: the next rebuild stops it again before it starts anything.
                    stuck.record(failed_stop);
                    return Err(error);
                }
            }
            Err(RebuildError::Hung {
                step: step.to_owned(),
                seconds: within.as_secs(),
            })
        }
    }
}

/// Waits for `child` and reads its standard output and error to their end, in whatever order they finish.
async fn collect(child: &mut Child) -> io::Result<(ExitStatus, Vec<u8>, Vec<u8>)> {
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let (status, stdout, stderr) = tokio::join!(child.wait(), read_pipe(stdout), read_pipe(stderr));
    Ok((status?, stdout?, stderr?))
}

/// Reads a pipe of a child to its end; a child that was not given a pipe has nothing to read.
async fn read_pipe<R: AsyncRead + Unpin>(pipe: Option<R>) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    if let Some(mut pipe) = pipe {
        pipe.read_to_end(&mut bytes).await?;
    }
    Ok(bytes)
}

/// A git call with fixed arguments, on the mirror at `mirror` when it is given. The configuration of git that the mirror
/// or the environment could carry is not read: the system and user configuration are off, and the hooks, the fsmonitor
/// and the external diff are fixed by `-c`, which beats any configuration. `ssh` is the only transport command.
fn git(mirror: Option<&Path>, arguments: &[&str]) -> ProcessCommand {
    let mut command = ProcessCommand::new(GIT);
    command.args([
        "-c",
        "core.hooksPath=/dev/null",
        "-c",
        "core.fsmonitor=false",
        "-c",
        "diff.external=",
        "-c",
        "protocol.ext.allow=never",
    ]);
    if let Some(mirror) = mirror {
        command.arg(format!("--git-dir={}", mirror.display()));
    }
    command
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

/// The state directory of the service: `$XDG_STATE_HOME/team-agents-hostctl`, or the same under `$HOME/.local/state`
/// when `XDG_STATE_HOME` is not an absolute path. The container does not mount it.
///
/// # Errors
/// [`RebuildError::NoStateDir`] when neither variable gives a directory.
fn state_dir() -> Result<PathBuf, RebuildError> {
    std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local").join("state")))
        .map(|base| base.join(STATE_DIR_NAME))
        .ok_or(RebuildError::NoStateDir)
}

/// Makes `path` and its missing parents a directory that only the owner may enter, and gives it.
///
/// # Errors
/// [`RebuildError::Prepare`] when the directory cannot be made or its mode cannot be set.
async fn private_dir(path: &Path) -> Result<(), RebuildError> {
    tokio::fs::DirBuilder::new()
        .recursive(true)
        .create(path)
        .await
        .map_err(|source| RebuildError::Prepare {
            path: path.to_owned(),
            source,
        })?;
    tokio::fs::set_permissions(path, std::fs::Permissions::from_mode(PRIVATE_DIR_MODE))
        .await
        .map_err(|source| RebuildError::Prepare {
            path: path.to_owned(),
            source,
        })
}

/// Makes the bare mirror of the pinned origin in `state`, if it is not there yet, and gives its path. `git init` on an
/// existing repository changes nothing.
///
/// # Errors
/// [`RebuildError`] when the state directory cannot be made or git cannot make the repository.
async fn prepare_mirror(state: &Path) -> Result<PathBuf, RebuildError> {
    private_dir(state).await?;
    let mirror = state.join(MIRROR_NAME);
    let mut command = git(None, &["init", "--bare", "--quiet"]);
    command.arg(&mirror);
    run("git init", command, COMMAND_WITHIN).await?;
    Ok(mirror)
}

/// Fetches `main` of `origin` into the mirror and gives the commit the mirror holds for it afterwards.
///
/// # Errors
/// [`RebuildError`] when git cannot fetch, or the fetched ref cannot be read.
async fn fetch_main(mirror: &Path, origin: &str) -> Result<String, RebuildError> {
    let refspec = format!("+refs/heads/main:{MIRROR_MAIN}");
    run(
        "git fetch origin",
        git(Some(mirror), &["fetch", "--quiet", "--no-tags", origin, &refspec]),
        COMMAND_WITHIN,
    )
    .await?;
    run(
        "git rev-parse main",
        git(Some(mirror), &["rev-parse", "--verify", MIRROR_MAIN]),
        COMMAND_WITHIN,
    )
    .await
}

/// Exports `commit` of the mirror into a fresh directory of `state` and gives its path. `git archive` writes a tar file
/// and tar unpacks it, so the export holds the files of the commit and no repository.
///
/// # Errors
/// [`RebuildError`] when the directory cannot be made, or git or tar cannot make the export.
async fn export(mirror: &Path, commit: &str, state: &Path) -> Result<PathBuf, RebuildError> {
    let dir = state.join(EXPORT_NAME);
    let archive = state.join(ARCHIVE_NAME);
    // A previous export that a stopped service left behind is replaced, not merged with the new one.
    remove_export(&dir).await;
    tokio::fs::create_dir(&dir)
        .await
        .map_err(|source| RebuildError::Prepare {
            path: dir.clone(),
            source,
        })?;
    run(
        "git archive",
        git(
            Some(mirror),
            &[
                "archive",
                "--format=tar",
                &format!("--output={}", archive.display()),
                commit,
            ],
        ),
        COMMAND_WITHIN,
    )
    .await?;
    let mut unpack = ProcessCommand::new(TAR);
    unpack.arg("-x").arg("-f").arg(&archive).arg("-C").arg(&dir);
    run("tar", unpack, COMMAND_WITHIN).await?;
    if let Err(source) = tokio::fs::remove_file(&archive).await {
        // The archive is only a copy of the export: a leftover is replaced by the next export.
        tracing::warn!(
            error = %error_chain(&source),
            path = %archive.display(),
            "cannot remove the archive of a build export"
        );
    }
    Ok(dir)
}

/// Removes the export of a build. A removal that fails is logged and not an error: the next export replaces the directory.
async fn remove_export(dir: &Path) {
    match tokio::fs::remove_dir_all(dir).await {
        Ok(()) => {}
        Err(source) if source.kind() == io::ErrorKind::NotFound => {}
        Err(source) => tracing::warn!(
            error = %error_chain(&source),
            path = %dir.display(),
            "cannot remove the export of a build"
        ),
    }
}

/// Runs the build command in `export` with `IMAGE` set to the image of `short`, as a transient systemd user unit: the
/// unit is stopped with every process it holds when the build runs past [`BUILD_WITHIN`], and systemd ends it at the
/// same bound.
///
/// # Errors
/// [`Halt::Failed`] when the build command cannot run, does not end in time, ends unsuccessfully, or its unit cannot be
/// stopped.
async fn build(settings: &Settings, export: &Path, short: &str, stuck: &StuckUnit) -> Result<(), Halt> {
    let Some((program, arguments)) = settings.build.split_first() else {
        return Err(Halt::Failed(RebuildError::NoBuildCommand));
    };
    let unit = build_unit_name(std::process::id(), short);
    let mut directory = OsString::from("--working-directory=");
    directory.push(export);
    let mut command = ProcessCommand::new(SYSTEMD_RUN);
    command
        .args(["--user", "--wait", "--pipe", "--collect", "--quiet", "-p"])
        .arg(format!("RuntimeMaxSec={}", BUILD_WITHIN.as_secs()))
        .arg("-p")
        .arg(format!("PartOf={HOSTCTL_UNIT}"))
        .arg(directory)
        .arg(format!("--unit={unit}"))
        .arg(format!("--setenv=IMAGE={}", main_reference(&settings.image, short)))
        .arg("--")
        .arg(program)
        .args(arguments);
    let mut unit_stop = ProcessCommand::new(SYSTEMCTL);
    unit_stop.args(["--user", "stop", &unit]);
    let output = run_build_unit("the build command", command, unit_stop, BUILD_WITHIN, stuck).await?;
    checked_output("the build command", &output)?;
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

/// Watches whether `origin/main` moved while a rebuild waits for the blockers: it fetches origin once a minute, and says
/// so when `main` is not the commit the rebuild stands on.
pub(super) struct MainWatch {
    /// The mirror that is fetched into.
    mirror: PathBuf,
    /// The origin that is fetched from; the configured one of the rebuild.
    origin: String,
    /// The commit the rebuild stands on.
    target: String,
    /// The instant from which origin is asked again.
    next_ask: tokio::time::Instant,
}

impl MainWatch {
    /// A watch on `origin` for a rebuild of `target`; the first ask comes after [`MAIN_POLL`].
    pub(super) fn new(mirror: PathBuf, origin: String, target: String) -> Self {
        Self {
            mirror,
            origin,
            target,
            next_ask: tokio::time::Instant::now() + MAIN_POLL,
        }
    }

    /// Whether `origin/main` is no longer the commit of the rebuild. Asks origin only when a minute has passed since the
    /// last ask. A failed ask is logged and counts as not moved: the rebuild goes on, and the next ask comes a minute later.
    pub(super) async fn moved(&mut self) -> bool {
        if tokio::time::Instant::now() < self.next_ask {
            return false;
        }
        self.next_ask = tokio::time::Instant::now() + MAIN_POLL;
        match fetch_main(&self.mirror, &self.origin).await {
            Ok(head) => head != self.target,
            Err(error) => {
                tracing::warn!(error = %error_chain(&error), "cannot ask origin whether main moved");
                false
            }
        }
    }
}

impl MainMoved for MainWatch {
    async fn moved(&mut self) -> bool {
        MainWatch::moved(self).await
    }
}

/// Fetches, builds, tags, and restarts the daemon on the image; starts over when `origin/main` moves while the restart
/// waits. Gives the text of the reply when the restart is done.
///
/// # Errors
/// [`Halt`] for a refusal, a failed step or a restart that stops.
async fn rebuild_in_order(settings: &Settings, mode: RestartMode, service: &Service) -> Result<String, Halt> {
    release_stuck(&service.stuck).await.map_err(|error| {
        Halt::Refused(format!(
            "refused: a build unit may still run, because its stop failed: {}; stop the unit by hand and ask again",
            error_chain(&error)
        ))
    })?;
    let Some(origin) = settings.origin.as_deref() else {
        return Err(Halt::Refused(
            "refused: hostctl.toml names no origin, which rebuild fetches main from; add `origin = \"<url>\"` and ask again"
                .to_owned(),
        ));
    };
    let state = state_dir()?;
    let mirror = prepare_mirror(&state).await?;
    let stuck = &service.stuck;
    let mirror_ref = mirror.as_path();
    let state_ref = state.as_path();
    let build_pass = move |pass| async move {
        let target = fetch_main(mirror_ref, origin).await?;
        let short = short_sha(&target);
        let export = export(mirror_ref, &target, state_ref).await?;
        let built = build(settings, &export, &short, stuck).await;
        // A unit whose stop failed may still write into the export: the export stays until its stop is confirmed.
        if stuck.recorded().is_none() {
            remove_export(&export).await;
        }
        built?;
        tag(settings, &short, pass).await?;
        let watch = MainWatch::new(mirror_ref.to_path_buf(), origin.to_owned(), target);
        Ok((short, watch))
    };
    match mode {
        RestartMode::Wait => rebuild_passes(settings, service, build_pass).await,
        RestartMode::Force => rebuild_passes_with(RestartMode::Force, settings, service, build_pass).await,
    }
}

/// Builds and restarts the passes of a rebuild, starting over while `origin/main` moves; gives the text of the reply
/// when the restart is done. `build_pass` builds one pass and gives the short sha of its image and its watch on origin.
///
/// # Errors
/// [`Halt`] for a failed pass, a refusal, or a restart that stops.
async fn rebuild_passes<W, F, Fut>(settings: &Settings, service: &Service, build_pass: F) -> Result<String, Halt>
where
    W: MainMoved,
    F: FnMut(Pass) -> Fut,
    Fut: Future<Output = Result<(String, W), Halt>>,
{
    rebuild_passes_with(RestartMode::Wait, settings, service, build_pass).await
}

/// The passes of [`rebuild_passes`], with the restart of each pass in `mode`: a forced rebuild restarts at once after
/// its first build, so no blocker is waited for and `origin/main` is never watched.
///
/// # Errors
/// [`Halt`] for a failed pass, a refusal, or a restart that stops.
async fn rebuild_passes_with<W, F, Fut>(
    mode: RestartMode,
    settings: &Settings,
    service: &Service,
    mut build_pass: F,
) -> Result<String, Halt>
where
    W: MainMoved,
    F: FnMut(Pass) -> Fut,
    Fut: Future<Output = Result<(String, W), Halt>>,
{
    let deadline = service.restart.wait_deadline();
    let mut pass = Pass::First;
    let mut passes = 0_u32;
    loop {
        passes = passes.saturating_add(1);
        let (short, mut watch) = build_pass(pass).await?;
        match restart::restart_in_order(mode, service, Some(&mut watch), deadline).await {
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

/// Carries out a rebuild asked by `from` in `mode` (force is refused unless the configuration allows it): admits it by the hourly limit of the restarts and of the rebuilds, logs it when admitted (and again
/// when it does not end done), and notifies the human with how it ended.
pub(super) async fn carry_out(mode: RestartMode, from: &str, service: &Service) -> Carried {
    // Refused before anything is fetched or built, and before the hourly limit is charged, as a forced restart is.
    if mode == RestartMode::Force && !service.restart.allows_force() {
        let reply = HostReply {
            outcome: HostOutcome::Failed,
            text: "refused: force is not allowed: the configuration says allow_force = false; rebuild without force"
                .to_owned(),
        };
        restart::notify_human(Asked::Rebuild, from, &reply, RestartNotice::Refusal, service).await;
        return Carried::unlogged(reply);
    }
    if !service.restart.admit_rebuild(Instant::now()) {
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
    let reply = match rebuild_in_order(&service.rebuild, mode, service).await {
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

/// Sends a rebuild in `mode` (a forced one restarts at once after its build) to the service at `socket`, writes its answer to `out` and gives the exit status it earns. The answer
/// may take as long as the build, the configured wait for the blockers, and the restart take.
///
/// # Errors
/// [`HostctlError::Notify`] when the request cannot be sent or no reply comes, [`HostctlError::Output`] when the answer
/// cannot be written.
pub(in crate::commands::hostctl) async fn send(
    socket: &Path,
    mode: RestartMode,
    wait_minutes: u32,
    out: &mut impl std::io::Write,
) -> Result<std::process::ExitCode, HostctlError> {
    let request = HostRequest::Rebuild {
        mode,
        from: FROM.to_owned(),
    };
    notify::send_request(socket, &request, out, answer_within(wait_minutes)).await
}

/// The `from` the CLI gives for a rebuild: the service logs it and notifies the human with it.
pub(in crate::commands::hostctl) const FROM: &str = "agent hostctl rebuild";

/// How long the client waits for the answer to a rebuild whose blocker wait is `wait_minutes`.
pub(in crate::commands::hostctl) fn answer_within(wait_minutes: u32) -> Duration {
    BUILD_WITHIN + Duration::from_secs(60 * u64::from(wait_minutes)) + CLIENT_MARGIN
}

#[cfg(test)]
mod tests;
