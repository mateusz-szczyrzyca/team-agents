//! `agent hostctl restart`: the restart of the daemon's units. The service waits until no blocker would be cut, or
//! restarts at once when the daemon does not answer, runs `systemctl --user restart` for each unit in order, waits for
//! the daemon to answer again, and tells the human how it ended. The client sends the mode and waits for the answer.

use std::io;
use std::io::Write;
use std::num::TryFromIntError;
use std::path::Path;
use std::process::{ExitCode, ExitStatus, Stdio};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use agent_core::hostctl::{HostConfig, HostOutcome, HostReply, HostRequest, HostVerb, RateLimit, RestartMode};
use tokio::process::Command as ProcessCommand;

use super::HostctlError;
use super::notify;
use super::serve::{self, Carried, Service};
use super::status::{self, Check, QueryError};
use crate::commands::restart_check;

/// The program that restarts the units; it is run with fixed arguments, never through a shell.
const SYSTEMCTL: &str = "systemctl";
/// How long a restart waits between two checks of the blockers.
const RESTART_POLL: Duration = Duration::from_secs(10);
/// How long the daemon may take to answer after its units are restarted.
const DAEMON_BACK_WITHIN: Duration = Duration::from_secs(60);
/// How long a restart waits between two asks of the daemon after its restart.
const DAEMON_BACK_POLL: Duration = Duration::from_secs(1);
/// The time the client allows beyond the wait for the blockers: the restarts and the wait for the daemon.
const CLIENT_MARGIN: Duration = Duration::from_secs(10 * 60);
/// The `from` the client gives: the service logs it and notifies the human with it.
const FROM: &str = "agent hostctl restart";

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
}

impl Settings {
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
        })
    }

    /// Whether a restart that comes at `now` is admitted by the hourly limit; a refused one is not counted.
    fn admit(&self, now: Instant) -> bool {
        // A poisoned lock still holds a limit whose state is written in whole steps, so the poison is ignored.
        self.limit.lock().unwrap_or_else(PoisonError::into_inner).admit(now)
    }
}

/// Why a restart could not be carried out: a refusal for now, or a failure.
enum Stop {
    /// The restart is not carried out now; the text says why and what to wait for.
    Refused(String),
    /// The restart failed; the error says where.
    Failed(RestartError),
}

/// Why a restart failed after it was admitted.
#[derive(Debug, thiserror::Error)]
pub(super) enum RestartError {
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
        return Carried::unlogged(HostReply {
            outcome: HostOutcome::Failed,
            text: "refused: force is not allowed: the configuration says allow_force = false; restart without force"
                .to_owned(),
        });
    }
    if !settings.admit(Instant::now()) {
        return Carried::unlogged(HostReply {
            outcome: HostOutcome::Refused,
            text: format!(
                "refused: {} restarts an hour is the most; ask again when the hour has passed",
                settings.per_hour
            ),
        });
    }
    // The line comes before the restart, as a notify's does: a request whose line cannot be written does nothing.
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
    notify_human(mode, from, &reply, service).await;
    Carried::logged(reply)
}

/// Waits for the blockers as `mode` asks, restarts the units and waits for the daemon; the reply says how it ended.
async fn restart_units(mode: RestartMode, service: &Service) -> HostReply {
    match restart_in_order(mode, service).await {
        Ok(text) => HostReply {
            outcome: HostOutcome::Done,
            text,
        },
        Err(Stop::Refused(text)) => HostReply {
            outcome: HostOutcome::Refused,
            text,
        },
        Err(Stop::Failed(error)) => serve::failure(&error),
    }
}

/// The steps of a restart: the wait for the blockers (not in force mode), the restart of each unit, the wait for the daemon.
async fn restart_in_order(mode: RestartMode, service: &Service) -> Result<String, Stop> {
    let settings = &service.restart;
    let silence = match mode {
        RestartMode::Wait => wait_for_blockers(service).await?,
        RestartMode::Force => None,
    };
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
async fn wait_for_blockers(service: &Service) -> Result<Option<String>, Stop> {
    let minutes = service.restart.wait_minutes;
    let deadline = Instant::now() + Duration::from_secs(60 * u64::from(minutes));
    loop {
        let blockers = match status::check_restart(&service.daemon_socket)
            .await
            .map_err(|error| Stop::Failed(RestartError::Probe(error)))?
        {
            Check::Silent(reason) => return Ok(Some(reason)),
            Check::Blockers(blockers) => blockers,
        };
        if blockers.is_empty() {
            return Ok(None);
        }
        if Instant::now() >= deadline {
            let lines: Vec<String> = blockers.iter().map(restart_check::line).collect();
            return Err(Stop::Refused(format!(
                "refused: still blocked after {minutes} minutes: {}; ask again when they are done",
                lines.join("; ")
            )));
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
        let output = ProcessCommand::new(SYSTEMCTL)
            .arg("--user")
            .arg("restart")
            .arg(unit)
            .stdin(Stdio::null())
            .output()
            .await
            .map_err(|source| {
                Stop::Failed(RestartError::Spawn {
                    unit: unit.clone(),
                    source,
                })
            })?;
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
    let deadline = Instant::now() + DAEMON_BACK_WITHIN;
    loop {
        if let status::Answer::Answering(report) = status::answer(socket).await {
            return Ok(report.trim_end().to_owned());
        }
        if Instant::now() >= deadline {
            return Err(Stop::Failed(RestartError::NoAnswer {
                seconds: DAEMON_BACK_WITHIN.as_secs(),
            }));
        }
        tokio::time::sleep(DAEMON_BACK_POLL).await;
    }
}

/// Tells the human what was asked, by whom, and how it ended. A notice that cannot be delivered is logged: the restart
/// has happened or not whatever the notice says.
async fn notify_human(mode: RestartMode, from: &str, reply: &HostReply, service: &Service) {
    let title = format!("hostctl restart: {}", serve::outcome_name(reply.outcome));
    let text = format!("asked by: {from}\nmode: {}\nresult: {}", mode_name(mode), reply.text);
    if let Err(error) = serve::deliver(&title, &text, service).await {
        tracing::warn!(
            error = %agent_runtime::process::error_chain(&error),
            "cannot notify the human of a restart"
        );
    }
}

/// The mode as the notice and the client's help write it.
fn mode_name(mode: RestartMode) -> &'static str {
    match mode {
        RestartMode::Wait => "wait",
        RestartMode::Force => "force",
    }
}

/// Sends a restart in `mode` to the service at `socket`, writes its answer to `out` and gives the exit status it earns.
/// The answer may take as long as the configured wait for the blockers, plus the time the restart and the daemon take.
///
/// # Errors
/// [`HostctlError::Notify`] when the request cannot be sent or no reply comes, [`HostctlError::Output`] when the answer
/// cannot be written.
pub(super) async fn send(
    socket: &Path,
    mode: RestartMode,
    wait_minutes: u32,
    out: &mut impl Write,
) -> Result<ExitCode, HostctlError> {
    let request = HostRequest::Restart {
        mode,
        from: FROM.to_owned(),
    };
    let answer_within = Duration::from_secs(60 * u64::from(wait_minutes)) + CLIENT_MARGIN;
    notify::send_request(socket, &request, out, answer_within).await
}
