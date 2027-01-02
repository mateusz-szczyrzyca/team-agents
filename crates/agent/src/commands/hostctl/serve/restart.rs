//! `agent hostctl restart`: the restart of the daemon's units. The service waits until no blocker would be cut, or
//! restarts at once when the daemon does not answer, runs `systemctl --user restart` for each unit in order, waits for
//! the daemon to answer again, and tells the human how it ended. The client sends the mode and waits for the answer.

use std::future::Future;
use std::io;
use std::io::Write;
use std::num::TryFromIntError;
use std::path::Path;
use std::process::{ExitCode, ExitStatus, Stdio};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use agent_core::hostctl::{HostConfig, HostOutcome, HostReply, HostRequest, HostVerb, RateLimit, RestartMode};
use tokio::process::Command as ProcessCommand;

use super::rebuild::MainWatch;
use super::{self as serve, Carried, RestartNotice, Service};
use crate::commands::hostctl::HostctlError;
use crate::commands::hostctl::notify;
use crate::commands::hostctl::status::{self, Check, QueryError};
use crate::commands::restart_check;

/// The program that restarts the units; it is run with fixed arguments, never through a shell.
const SYSTEMCTL: &str = "systemctl";
/// How long a restart waits between two checks of the blockers.
const RESTART_POLL: Duration = Duration::from_secs(10);
/// The lease a waiting restart asks for on each poll: long enough to cover the next poll and the check, so the drain
/// ends by itself within this time if the helper stops asking.
const DRAIN_LEASE_SECONDS: u64 = 6 * RESTART_POLL.as_secs();
/// How long the daemon may take to answer after its units are restarted.
const DAEMON_BACK_WITHIN: Duration = Duration::from_secs(60);
/// How long a restart waits between two asks of the daemon after its restart.
const DAEMON_BACK_POLL: Duration = Duration::from_secs(1);
/// How long one `systemctl --user restart` may take: a unit that does not finish in it is given up, so a stuck job does
/// not hold the service's one slot for ever. The job itself may go on in systemd.
const SYSTEMCTL_WITHIN: Duration = Duration::from_secs(60);
/// The time the client allows beyond the wait for the blockers: the restarts and the wait for the daemon.
pub(super) const CLIENT_MARGIN: Duration = Duration::from_mins(10);
/// The `from` the CLI gives: the service logs it and notifies the human with it.
pub(in crate::commands::hostctl) const FROM: &str = "agent hostctl restart";

/// What the service keeps for `restart`: the units, the wait for the blockers, whether `force` is accepted, and the
/// hourly limit on the restarts it carries out.
pub(super) struct Settings {
    /// The units, in the order they are restarted; never empty.
    units: Vec<String>,
    /// The minutes that a restart waits for the blockers to clear; at least one.
    wait_minutes: u32,
    /// Whether `force` is accepted.
    allow_force: bool,
    /// The restarts an hour that are admitted; the ones after them are refused until the hour has passed.
    per_hour: usize,
    /// The restarts admitted in the last hour; a mutex that is never held across an await.
    limit: Mutex<RateLimit>,
    /// The rebuilds admitted in the last hour, counted when they are admitted, so a rebuild whose build fails still uses
    /// one; a mutex that is never held across an await.
    rebuilds: Mutex<RateLimit>,
}

impl Settings {
    /// Whether the configuration accepts `force` (`allow_force`), for a restart and for the restart of a rebuild.
    pub(super) fn allows_force(&self) -> bool {
        self.allow_force
    }

    /// The settings of `config`.
    ///
    /// # Errors
    /// [`TryFromIntError`] when `restarts_per_hour` does not fit a count of restarts.
    pub(super) fn from_config(config: &HostConfig) -> Result<Self, TryFromIntError> {
        let per_hour = usize::try_from(config.restarts_per_hour())?;
        Ok(Self {
            units: config.units().to_vec(),
            wait_minutes: config.wait_minutes(),
            allow_force: config.allow_force(),
            per_hour,
            limit: Mutex::new(RateLimit::new(per_hour, serve::HOUR)),
            rebuilds: Mutex::new(RateLimit::new(per_hour, serve::HOUR)),
        })
    }

    /// Whether a restart that comes at `now` would be admitted by the hourly limit; nothing is charged.
    pub(super) fn has_room(&self, now: Instant) -> bool {
        // A poisoned lock still holds a limit whose state is written in whole steps, so the poison is ignored.
        self.limit.lock().unwrap_or_else(PoisonError::into_inner).has_room(now)
    }

    /// Admits a rebuild that comes at `now`: it needs room in the hourly limit of restarts, and it takes one of the
    /// rebuilds of the hour before anything is fetched or built, so a rebuild whose build fails still counts. Nothing is
    /// taken when it is refused.
    pub(super) fn admit_rebuild(&self, now: Instant) -> bool {
        // A poisoned lock still holds a limit whose state is written in whole steps, so the poison is ignored.
        self.has_room(now) && self.rebuilds.lock().unwrap_or_else(PoisonError::into_inner).admit(now)
    }

    /// The reply text of a restart that the hourly limit refuses.
    pub(super) fn refusal_text(&self) -> String {
        format!(
            "refused: {} restarts an hour is the most; ask again when the hour has passed",
            self.per_hour
        )
    }

    /// The deadline of a wait for the blockers that starts now: `wait_minutes` from now.
    pub(super) fn wait_deadline(&self) -> tokio::time::Instant {
        tokio::time::Instant::now() + Duration::from_secs(60 * u64::from(self.wait_minutes))
    }

    /// Charges the hourly limit with the restart that runs at `now`; false when the window is full.
    fn charge(&self, now: Instant) -> bool {
        self.limit.lock().unwrap_or_else(PoisonError::into_inner).admit(now)
    }
}

/// A watch on `origin/main` while a rebuild waits for the blockers: says whether `main` moved away from the commit of
/// the rebuild.
pub(super) trait MainMoved {
    /// Whether `origin/main` is no longer the commit of the rebuild.
    fn moved(&mut self) -> impl Future<Output = bool> + Send;
}

/// Why a restart could not be carried out: a refusal for now, or a failure. A rebuild also gets [`Stop::Moved`] while
/// it waits for the blockers.
pub(super) enum Stop {
    /// The restart is not carried out now; the text says why and what to wait for.
    Refused(String),
    /// The restart failed; the error says where.
    Failed(RestartError),
    /// While a rebuild waited, `origin/main` moved to a newer commit: the rebuild starts over with it.
    Moved,
}

/// What a restart is asked for: a restart of the daemon, or a rebuild of its image followed by a restart. The notice
/// names it, and the rebuild's notice shows the wait it makes, as the restart does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Asked {
    /// A restart asked in `mode`.
    Restart(RestartMode),
    /// A rebuild; it waits for the blockers as a restart does.
    Rebuild,
}

impl Asked {
    /// The verb as the log and the notice name it.
    fn verb(self) -> &'static str {
        match self {
            Self::Restart(_) => HostVerb::Restart.name(),
            Self::Rebuild => HostVerb::Rebuild.name(),
        }
    }

    /// The mode as the notice writes it.
    fn mode(self) -> &'static str {
        match self {
            Self::Restart(mode) => mode_name(mode),
            Self::Rebuild => "wait",
        }
    }
}

/// Why a restart failed after it was admitted.
#[derive(Debug, thiserror::Error)]
pub(super) enum RestartError {
    /// The restart program did not end in time for a unit; it is stopped, and the unit may be left half restarted.
    #[error("systemctl --user restart {unit:?} did not end within {seconds} seconds")]
    Hung {
        /// The unit that was to be restarted.
        unit: String,
        /// The bound in seconds.
        seconds: u64,
    },
    /// The restart program cannot be started for a unit.
    #[error("cannot start systemctl for the unit {unit:?}")]
    Spawn {
        /// The unit that was to be restarted.
        unit: String,
        /// What the operating system said.
        #[source]
        source: io::Error,
    },
    /// The restart program ends unsuccessfully for a unit.
    #[error("systemctl --user restart {unit:?} ended with {status}: {stderr}")]
    Unit {
        /// The unit that was to be restarted.
        unit: String,
        /// How the program ended.
        status: ExitStatus,
        /// What the program wrote to its standard error, for the human to read.
        stderr: String,
    },
    /// The daemon does not answer after its units were restarted.
    #[error("the daemon does not answer {seconds} seconds after its restart")]
    NoAnswer {
        /// The bound in seconds.
        seconds: u64,
    },
    /// The daemon answered the restart check with another reply than asked, so its state is not known.
    #[error("the daemon answered the restart check with another reply")]
    Probe(#[source] QueryError),
}

/// Carries out a restart asked by `from` in `mode`: refuses force unless it is allowed, admits the restart by the hourly
/// limit, logs the request when it is admitted (and again when it does not end done), and notifies the human with how
/// it ended.
pub(super) async fn carry_out(mode: RestartMode, from: &str, service: &Service) -> Carried {
    let settings = &service.restart;
    if mode == RestartMode::Force && !settings.allow_force {
        let text = "refused: force is not allowed: the configuration says allow_force = false; restart without force";
        return refuse(mode, from, HostOutcome::Failed, text.to_owned(), service).await;
    }
    if !settings.has_room(Instant::now()) {
        return refuse(mode, from, HostOutcome::Refused, settings.refusal_text(), service).await;
    }
    // The line comes before the restart, as a notify's does: a request whose line cannot be written does nothing.
    // Its first line means admitted: it says done before anything ran, and a second line gives the real outcome.
    if let Err(error) = service.record(HostVerb::Restart.name(), from, HostOutcome::Done).await {
        return Carried::unlogged(serve::failure(&error));
    }
    let reply = restart_units(mode, service).await;
    if reply.outcome != HostOutcome::Done {
        // The first line said done: a second line gives the outcome, so the log stays true.
        if let Err(log_error) = service.record(HostVerb::Restart.name(), from, reply.outcome).await {
            tracing::warn!(
                error = %agent_runtime::process::error_chain(&log_error),
                "cannot log the outcome of a restart after its line"
            );
        }
    }
    // A restart that waited for the blockers and gave up is a refusal; a restart that ran is an outcome.
    let notice = match reply.outcome {
        HostOutcome::Refused => RestartNotice::Refusal,
        HostOutcome::Done | HostOutcome::Failed => RestartNotice::Outcome,
    };
    notify_human(Asked::Restart(mode), from, &reply, notice, service).await;
    Carried::logged(reply)
}

/// Answers a restart that is not carried out and tells the human why: every request that is refused is notified too.
async fn refuse(mode: RestartMode, from: &str, outcome: HostOutcome, text: String, service: &Service) -> Carried {
    let reply = HostReply { outcome, text };
    notify_human(Asked::Restart(mode), from, &reply, RestartNotice::Refusal, service).await;
    Carried::unlogged(reply)
}

/// Waits for the blockers as `mode` asks, restarts the units and waits for the daemon; the reply says how it ended.
async fn restart_units(mode: RestartMode, service: &Service) -> HostReply {
    let deadline = service.restart.wait_deadline();
    match restart_in_order::<MainWatch>(mode, service, None, deadline).await {
        Ok(text) => HostReply {
            outcome: HostOutcome::Done,
            text,
        },
        Err(Stop::Refused(text)) => HostReply {
            outcome: HostOutcome::Refused,
            text,
        },
        Err(Stop::Failed(error)) => serve::failure(&error),
        // Only a rebuild waits with a watch on origin/main, so a restart is never moved.
        Err(Stop::Moved) => HostReply {
            outcome: HostOutcome::Refused,
            text: "refused: origin/main moved while the restart waited; ask again".to_owned(),
        },
    }
}

/// The steps of a restart: the wait for the blockers (not in force mode), the restart of each unit, the wait for the daemon.
pub(super) async fn restart_in_order<W: MainMoved>(
    mode: RestartMode,
    service: &Service,
    watch: Option<&mut W>,
    deadline: tokio::time::Instant,
) -> Result<String, Stop> {
    let settings = &service.restart;
    let silence = match mode {
        RestartMode::Wait => wait_for_blockers(service, watch, deadline).await?,
        RestartMode::Force => None,
    };
    // The hourly limit is charged when the restart runs, so a wait for the blockers does not use up the window.
    if !settings.charge(Instant::now()) {
        return Err(Stop::Refused(format!(
            "refused: {} restarts an hour is the most; ask again when the hour has passed",
            settings.per_hour
        )));
    }
    restart_each(&settings.units).await?;
    let report = wait_for_daemon(&service.daemon_socket).await?;
    let units = settings.units.join(", ");
    Ok(match silence {
        Some(reason) => format!("restarted {units} at once, the daemon did not answer ({reason}); {report}"),
        None => format!("restarted {units}; {report}"),
    })
}

/// Waits until no blocker would be cut, checking every [`RESTART_POLL`] for as long as the configuration's wait.
/// Returns why the daemon was not asked when it does not answer: then nothing can be cut and nothing is waited for.
///
/// # Errors
/// [`Stop::Refused`] when the blockers are still there when the wait ends, [`Stop::Failed`] when the daemon answers the
/// check with another reply.
async fn wait_for_blockers<W: MainMoved>(
    service: &Service,
    mut watch: Option<&mut W>,
    deadline: tokio::time::Instant,
) -> Result<Option<String>, Stop> {
    let minutes = service.restart.wait_minutes;
    // The error chains of the drain failures already logged by this wait: each kind is told once, not at every poll.
    let mut noted: Vec<String> = Vec::new();
    loop {
        // The drain is best effort: the restart check that follows decides whether the daemon answers. A failure is
        // logged once per kind; an older daemon's refusal says that the wait goes on as before.
        if let Err(error) = status::drain_for_restart(&service.daemon_socket, DRAIN_LEASE_SECONDS).await {
            let chain = agent_runtime::process::error_chain(&error);
            if !noted.contains(&chain) {
                if status::older_daemon(&error) {
                    tracing::warn!(
                        error = %chain,
                        "the daemon does not know drain_for_restart; waiting for the blockers as before"
                    );
                } else {
                    tracing::warn!(
                        error = %chain,
                        "the daemon did not take drain_for_restart; waiting for the blockers without the drain"
                    );
                }
                noted.push(chain);
            }
        }
        let waiting = match status::check_restart(&service.daemon_socket)
            .await
            .map_err(|error| Stop::Failed(RestartError::Probe(error)))?
        {
            Check::Silent(reason) => return Ok(Some(reason)),
            Check::Blockers(blockers) if blockers.is_empty() => return Ok(None),
            Check::Blockers(blockers) => {
                let lines: Vec<String> = blockers.iter().map(restart_check::line).collect();
                lines.join("; ")
            }
            // A daemon that is slow to answer may be busy, not dead: it is asked again, and not restarted.
            Check::Unknown(reason) => reason,
        };
        if tokio::time::Instant::now() >= deadline {
            return Err(Stop::Refused(format!(
                "refused: still blocked after {minutes} minutes: {waiting}; ask again when they are done"
            )));
        }
        if let Some(watch) = watch.as_mut()
            && watch.moved().await
        {
            return Err(Stop::Moved);
        }
        tokio::time::sleep(RESTART_POLL).await;
    }
}

/// Restarts each unit in order with `systemctl --user restart`; the first one that fails stops the restart.
///
/// # Errors
/// [`Stop::Failed`] when a unit cannot be restarted.
async fn restart_each(units: &[String]) -> Result<(), Stop> {
    for unit in units {
        let mut command = ProcessCommand::new(SYSTEMCTL);
        command
            .arg("--user")
            .arg("restart")
            .arg(unit)
            .stdin(Stdio::null())
            .kill_on_drop(true);
        // Dropping the timed-out future kills the program, so a stuck job does not outlive the service's bound.
        let output = match tokio::time::timeout(SYSTEMCTL_WITHIN, command.output()).await {
            Ok(result) => result.map_err(|source| {
                Stop::Failed(RestartError::Spawn {
                    unit: unit.clone(),
                    source,
                })
            })?,
            Err(_elapsed) => {
                return Err(Stop::Failed(RestartError::Hung {
                    unit: unit.clone(),
                    seconds: SYSTEMCTL_WITHIN.as_secs(),
                }));
            }
        };
        if !output.status.success() {
            // The message shows what the program wrote; bytes that are not text show as replacement characters.
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            return Err(Stop::Failed(RestartError::Unit {
                unit: unit.clone(),
                status: output.status,
                stderr,
            }));
        }
    }
    Ok(())
}

/// Asks the daemon until it answers, for [`DAEMON_BACK_WITHIN`]; the answer is its report, which names its versions.
///
/// # Errors
/// [`Stop::Failed`] when the daemon does not answer in time.
async fn wait_for_daemon(socket: &Path) -> Result<String, Stop> {
    // The bound covers the asks too: an ask that is still in flight when the bound ends is not an answer.
    let answer = tokio::time::timeout(DAEMON_BACK_WITHIN, async {
        loop {
            if let status::Answer::Answering(report) = status::answer(socket).await {
                return report;
            }
            tokio::time::sleep(DAEMON_BACK_POLL).await;
        }
    })
    .await;
    match answer {
        Ok(report) => Ok(report.trim_end().to_owned()),
        Err(_elapsed) => Err(Stop::Failed(RestartError::NoAnswer {
            seconds: DAEMON_BACK_WITHIN.as_secs(),
        })),
    }
}

/// The most characters of a requester's name: the notice repeats it, so it is kept short.
const REQUESTER_MAX_CHARS: usize = 120;

/// Why the requester of a restart is refused: it is text the client chose, and it goes into the notice and the log.
#[derive(Debug, thiserror::Error)]
pub(super) enum RequesterError {
    /// The requester has more characters than [`REQUESTER_MAX_CHARS`].
    #[error("failed: the requester is longer than {max} characters")]
    TooLong {
        /// The most characters a requester may have.
        max: usize,
    },
    /// The requester has a control character, such as an escape sequence; it must be plain text.
    #[error("failed: the requester has a control character; it must be plain text")]
    Control,
}

/// Checks the requester of a restart: plain text of at most [`REQUESTER_MAX_CHARS`] characters.
///
/// # Errors
/// [`RequesterError::TooLong`] when it is longer, [`RequesterError::Control`] when it has a control character.
pub(super) fn check_requester(from: &str) -> Result<(), RequesterError> {
    if from.chars().count() > REQUESTER_MAX_CHARS {
        return Err(RequesterError::TooLong {
            max: REQUESTER_MAX_CHARS,
        });
    }
    if from.chars().any(char::is_control) {
        return Err(RequesterError::Control);
    }
    Ok(())
}

/// Tells the human what was asked, by whom, and how it ended. A notice that cannot be delivered is logged: the restart
/// has happened or not whatever the notice says. A notice past the hourly limit of its budget is logged and not sent.
pub(super) async fn notify_human(
    asked: Asked,
    from: &str,
    reply: &HostReply,
    notice: RestartNotice,
    service: &Service,
) {
    if !service.admit_restart_notice(notice, Instant::now()) {
        tracing::warn!("cannot notify the human of a restart: the restart notices of this hour are used up");
        return;
    }
    let title = format!("hostctl {}: {}", asked.verb(), serve::outcome_name(reply.outcome));
    let text = format!("asked by: {from}\nmode: {}\nresult: {}", asked.mode(), reply.text);
    if let Err(error) = serve::deliver(&title, &text, service).await {
        tracing::warn!(
            error = %agent_runtime::process::error_chain(&error),
            "cannot notify the human of a restart"
        );
    }
}

#[cfg(test)]
mod tests;

/// The mode as the notice and the client's help write it.
fn mode_name(mode: RestartMode) -> &'static str {
    match mode {
        RestartMode::Wait => "wait",
        RestartMode::Force => "force",
    }
}

/// Sends a restart in `mode` asked by `from` to the service at `socket`, writes its answer to `out` and gives the exit
/// status it earns. The answer may take as long as the configured wait for the blockers, plus the time the restart and
/// the daemon take.
///
/// # Errors
/// [`HostctlError::Notify`] when the request cannot be sent or no reply comes, [`HostctlError::Output`] when the answer
/// cannot be written.
pub(in crate::commands::hostctl) async fn send(
    socket: &Path,
    mode: RestartMode,
    wait_minutes: u32,
    from: &str,
    out: &mut impl Write,
) -> Result<ExitCode, HostctlError> {
    let request = HostRequest::Restart {
        mode,
        from: from.to_owned(),
    };
    notify::send_request(socket, &request, out, answer_within(wait_minutes)).await
}

/// How long the client waits for the answer to a restart whose blocker wait is `wait_minutes`.
pub(in crate::commands::hostctl) fn answer_within(wait_minutes: u32) -> Duration {
    Duration::from_secs(60 * u64::from(wait_minutes)) + CLIENT_MARGIN
}

/// Sends a restart in `mode` asked by `from` with the supervisor `token` to the service at `socket`, writes its answer
/// to `out` and gives the exit status it earns.
///
/// # Errors
/// [`HostctlError::Notify`] when the request cannot be sent or no reply comes, [`HostctlError::Output`] when the answer
/// cannot be written.
pub(in crate::commands::hostctl) async fn send_authenticated(
    socket: &Path,
    mode: RestartMode,
    wait_minutes: u32,
    from: &str,
    token: &agent_core::protocol::ControlToken,
    out: &mut impl Write,
) -> Result<ExitCode, HostctlError> {
    let request = HostRequest::Restart {
        mode,
        from: from.to_owned(),
    };
    notify::send_authenticated(socket, &request, Some(token), out, answer_within(wait_minutes)).await
}
