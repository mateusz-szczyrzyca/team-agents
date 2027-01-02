//! The report of `agent hostctl status`: what the daemon says about itself, and what a restart would cut.

use std::io::Write;
use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

use agent_core::decide::restart::RestartBlocker;
use agent_core::protocol::{Command, Failure, FailureKind, Reply, RequestId, StatusRequest, Versions};

use super::HostctlError;
use crate::client::{ClientError, Connection};
use crate::commands::control::{CLIENT, ControlError, unexpected};
use crate::commands::restart_check;

/// The file of the daemon's socket in its `AGENTS_HOME`: the name the daemon binds, as `agent-runtime` gives it.
pub(crate) const SOCKET_FILE: &str = "agent.sock";

/// Why the daemon could not be asked for its report.
#[derive(Debug, thiserror::Error)]
pub(crate) enum QueryError {
    /// The daemon cannot be reached or does not answer.
    #[error(transparent)]
    Client(#[from] ClientError),
    /// The daemon answered with something else than what was asked.
    #[error(transparent)]
    Control(#[from] ControlError),
}

/// Whether the daemon refused `drain_for_restart` as an older daemon that does not know the command: its decoder
/// rejects the command before it reads the request's ID, so the error answers request 0 or is an invalid refusal.
pub(crate) fn older_daemon(error: &QueryError) -> bool {
    matches!(
        error,
        QueryError::Client(
            ClientError::WrongAnswer {
                found: RequestId(0),
                ..
            } | ClientError::Refused(Failure {
                kind: FailureKind::Invalid,
                ..
            })
        )
    )
}

/// What the daemon said when it was asked.
#[derive(Debug, PartialEq, Eq)]
struct DaemonReport {
    /// The versions of the daemon, when it told them.
    versions: Option<Versions>,
    /// What a restart would cut now; empty when nothing would be cut.
    blockers: Vec<RestartBlocker>,
}

/// How long the daemon may take to answer before it counts as not answering.
const DAEMON_TIMEOUT: Duration = Duration::from_secs(10);

/// What a restart check of the daemon found.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Check {
    /// The daemon answered: these are the blockers a restart would cut, empty when nothing would be cut.
    Blockers(Vec<RestartBlocker>),
    /// The daemon does not answer: no run can be cut, so there is nothing to wait for. The text says why. Nothing listens
    /// on its socket, or it closed the connection without an answer.
    Silent(String),
    /// The daemon did not answer in time: it may be alive and busy, so it is asked again and not restarted. The text
    /// says why.
    Unknown(String),
}

/// What the service tells of the daemon when it is asked for its report.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Answer {
    /// The daemon answered; the text is its report, with each line ended by a newline.
    Answering(String),
    /// The daemon is alive but busy: it did not answer in time or was too busy to take the connection; the text names
    /// its socket and the reason.
    Busy(String),
    /// The daemon did not answer at all: nothing listens on its socket or it closed the connection without an answer;
    /// the text names its socket and the reason.
    Silent(String),
}

/// Asks the daemon at `socket` for its report. A daemon that does not answer in [`DAEMON_TIMEOUT`], or is too slow or
/// busy to accept the connection, is alive and [`Answer::Busy`]. A daemon that is not running or closes the connection
/// without an answer is [`Answer::Silent`], as is any other failure.
pub(crate) async fn answer(socket: &Path) -> Answer {
    match tokio::time::timeout(DAEMON_TIMEOUT, query(socket)).await {
        Ok(Ok(report)) => Answer::Answering(report_text(&report)),
        Ok(Err(QueryError::Client(error))) if silent(&error) => {
            Answer::Silent(silent_text(socket, &agent_runtime::process::error_chain(&error)))
        }
        Ok(Err(QueryError::Client(error))) if slow(&error) => {
            Answer::Busy(busy_text(socket, &agent_runtime::process::error_chain(&error)))
        }
        Ok(Err(error)) => Answer::Silent(silent_text(socket, &agent_runtime::process::error_chain(&error))),
        Err(_elapsed) => Answer::Busy(busy_text(socket, &format!("no answer within {DAEMON_TIMEOUT:?}"))),
    }
}

/// The one-line report of a daemon that does not answer at `socket`, with `reason` saying why.
fn silent_text(socket: &Path, reason: &str) -> String {
    format!("daemon does not answer at {}: {reason}\n", socket.display())
}

/// The one-line report of a daemon that is alive but busy at `socket`, with `reason` saying why.
fn busy_text(socket: &Path, reason: &str) -> String {
    format!("daemon is alive but busy at {}: {reason}\n", socket.display())
}

/// How long the client waits for the service's answer to the status verb: the service asks the daemon for up to
/// [`DAEMON_TIMEOUT`].
pub(in crate::commands::hostctl) const STATUS_ANSWER_TIMEOUT: Duration = Duration::from_secs(30);
/// The `from` the status client gives: the service logs it and does nothing else with it.
pub(in crate::commands::hostctl) const STATUS_FROM: &str = "agent hostctl status";

/// Asks the service at `socket` for the daemon's status, writes its answer to `out` and gives the exit status it earns:
/// 0 when the daemon answered, 1 when it did not or the service failed, 75 when another request holds the service.
///
/// # Errors
/// [`HostctlError::Notify`] when the request cannot be sent or no reply comes, [`HostctlError::Output`] when the answer
/// cannot be written.
pub(crate) async fn send(socket: &Path, out: &mut impl Write) -> Result<ExitCode, HostctlError> {
    let request = agent_core::hostctl::HostRequest::Status {
        from: STATUS_FROM.to_owned(),
    };
    super::notify::send_request(socket, &request, out, STATUS_ANSWER_TIMEOUT).await
}

/// Asks the service at `socket` for the daemon's status carrying the supervisor `token`, writes its answer to `out` and
/// gives the exit status it earns.
///
/// # Errors
/// [`HostctlError::Notify`] when the request cannot be sent or no reply comes, [`HostctlError::Output`] when the answer
/// cannot be written.
pub(crate) async fn send_authenticated(
    socket: &Path,
    token: &agent_core::protocol::ControlToken,
    out: &mut impl Write,
) -> Result<ExitCode, HostctlError> {
    let request = agent_core::hostctl::HostRequest::Status {
        from: STATUS_FROM.to_owned(),
    };
    super::notify::send_authenticated(socket, &request, Some(token), out, STATUS_ANSWER_TIMEOUT).await
}

/// Asks the daemon at `socket` and writes its report to `out`. The exit status is success when the daemon answers or is
/// alive but busy, whatever it says about a restart, and failure when it is silent; the reason is written too.
///
/// # Errors
/// [`HostctlError::Output`] when the report cannot be written.
pub(crate) async fn report(socket: &Path, out: &mut impl Write) -> Result<ExitCode, HostctlError> {
    let (exit, text) = match answer(socket).await {
        Answer::Answering(text) | Answer::Busy(text) => (ExitCode::SUCCESS, text),
        Answer::Silent(text) => (ExitCode::FAILURE, text),
    };
    out.write_all(text.as_bytes()).map_err(HostctlError::Output)?;
    out.flush().map_err(HostctlError::Output)?;
    Ok(exit)
}

/// The lines of the report of a daemon that answers, each ended by a newline.
fn report_text(report: &DaemonReport) -> String {
    let nothing_cut = report.blockers.is_empty().then(|| "nothing would be cut".to_owned());
    std::iter::once(daemon_line(report.versions.as_ref()))
        .chain(nothing_cut)
        .chain(report.blockers.iter().map(restart_check::line))
        .map(|line| line + "\n")
        .collect()
}

/// Asks the daemon at `socket` what a restart would cut. A daemon that is not running (nothing listens at the socket)
/// or closes the connection without an answer is [`Check::Silent`]: it is dead. A daemon that does not answer in time,
/// does not accept the connection in time, or refuses the connection for another reason (such as a full listen backlog,
/// `WouldBlock`) is [`Check::Unknown`]: it may be alive and busy. A daemon that answers with another reply is an error,
/// because a restart must not go ahead on a daemon whose state is unknown.
///
/// # Errors
/// [`QueryError`] when the daemon answers with another reply than the restart check, or the connection fails otherwise.
pub(crate) async fn check_restart(socket: &Path) -> Result<Check, QueryError> {
    match tokio::time::timeout(DAEMON_TIMEOUT, ask_blockers(socket)).await {
        Ok(Ok(blockers)) => Ok(Check::Blockers(blockers)),
        Ok(Err(QueryError::Client(error))) if silent(&error) => Ok(Check::Silent(format!(
            "daemon does not answer at {}: {}",
            socket.display(),
            agent_runtime::process::error_chain(&error)
        ))),
        Ok(Err(QueryError::Client(error))) if slow(&error) => Ok(Check::Unknown(format!(
            "daemon does not answer at {}: {}",
            socket.display(),
            agent_runtime::process::error_chain(&error)
        ))),
        Ok(Err(error)) => Err(error),
        Err(_elapsed) => Ok(Check::Unknown(format!(
            "daemon does not answer at {} within {DAEMON_TIMEOUT:?}",
            socket.display()
        ))),
    }
}

/// Whether a request failed because nothing answers at the socket: no daemon runs, nothing listens, or the daemon closed
/// the connection without an answer. Any other connect failure is not silence: a listener with a full backlog refuses
/// the connection with `WouldBlock` while the daemon is alive.
fn silent(error: &ClientError) -> bool {
    matches!(error, ClientError::NotRunning { .. } | ClientError::Closed)
}

/// Whether a request failed because the daemon was too slow to accept it or to answer it, or could not accept it for
/// another reason: it may be alive and busy, so it is asked again and not restarted.
fn slow(error: &ClientError) -> bool {
    matches!(
        error,
        ClientError::ConnectTimeout { .. } | ClientError::Timeout { .. } | ClientError::Connect { .. }
    )
}

/// Asks the daemon at `socket` to start no new run for `lease_seconds`; a new ask renews the lease from now.
///
/// # Errors
/// [`QueryError`] when the daemon cannot be reached or answers with another reply than the acknowledgement.
pub(crate) async fn drain_for_restart(socket: &Path, lease_seconds: u64) -> Result<(), QueryError> {
    match tokio::time::timeout(DAEMON_TIMEOUT, ask_drain(socket, lease_seconds)).await {
        Ok(answer) => answer,
        // A busy daemon is asked again at the next poll, as `check_restart` does; this poll's ask is given up.
        Err(_elapsed) => Err(ClientError::Timeout {
            waited: DAEMON_TIMEOUT,
        }
        .into()),
    }
}

/// Sends `drain_for_restart` to the daemon at `socket` and checks that the answer is the acknowledgement.
///
/// # Errors
/// [`QueryError`] when the daemon cannot be reached or answers with another reply than the acknowledgement.
async fn ask_drain(socket: &Path, lease_seconds: u64) -> Result<(), QueryError> {
    let mut connection = Connection::connect(socket).await?;
    let reply = connection
        .request(CLIENT, Command::DrainForRestart { lease_seconds })
        .await?;
    if !matches!(reply, Reply::DrainForRestart { .. }) {
        return Err(unexpected(&reply).into());
    }
    Ok(())
}

/// Asks the daemon at `socket` for what a restart would cut.
///
/// # Errors
/// [`QueryError`] when the daemon cannot be reached or answers with another reply than the restart check.
async fn ask_blockers(socket: &Path) -> Result<Vec<RestartBlocker>, QueryError> {
    let mut connection = Connection::connect(socket).await?;
    let reply = connection.request(CLIENT, Command::RestartCheck).await?;
    let Reply::RestartCheck { blockers } = reply else {
        return Err(unexpected(&reply).into());
    };
    Ok(blockers)
}

/// Asks the daemon at `socket` for its versions, then for what a restart would cut. The versions are read before the
/// restart check, because the next answer replaces them on the connection.
///
/// # Errors
/// [`QueryError`] when the daemon cannot be reached or answers with another reply than asked.
async fn query(socket: &Path) -> Result<DaemonReport, QueryError> {
    let mut connection = Connection::connect(socket).await?;
    let reply = connection
        .request_status(CLIENT, Command::Status(StatusRequest { target: None }))
        .await?;
    if !matches!(reply, Reply::Teams { .. } | Reply::Overview { .. }) {
        return Err(unexpected(&reply).into());
    }
    let versions = connection.daemon_versions().cloned();
    let reply = connection.request(CLIENT, Command::RestartCheck).await?;
    let Reply::RestartCheck { blockers } = reply else {
        return Err(unexpected(&reply).into());
    };
    Ok(DaemonReport { versions, blockers })
}

/// The line that tells the daemon's versions, or that it did not tell them.
pub(crate) fn daemon_line(versions: Option<&Versions>) -> String {
    match versions {
        Some(versions) => format!(
            "daemon answers: agent {} · agent-core {} · agent-runtime {} · agent-web {}",
            versions.agent, versions.agent_core, versions.agent_runtime, versions.agent_web
        ),
        None => "daemon answers, its versions are not told".to_owned(),
    }
}
