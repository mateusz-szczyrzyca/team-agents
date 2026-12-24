//! The report of `agent hostctl status`: what the daemon says about itself, and what a restart would cut.

use std::io::Write;
use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

use agent_core::decide::restart::RestartBlocker;
use agent_core::protocol::{Command, Reply, StatusRequest, Versions};

use super::HostctlError;
use crate::client::{ClientError, Connection};
use crate::commands::control::{CLIENT, ControlError, unexpected};
use crate::commands::restart_check;

/// The file of the daemon's socket in its `AGENTS_HOME`: the name the daemon binds, as `agent-runtime` gives it.
pub(crate) const SOCKET_FILE: &str = "agent.sock";

/// Why the daemon could not be asked for its report.
#[derive(Debug, thiserror::Error)]
enum QueryError {
    /// The daemon cannot be reached or does not answer.
    #[error(transparent)]
    Client(#[from] ClientError),
    /// The daemon answered with something else than what was asked.
    #[error(transparent)]
    Control(#[from] ControlError),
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

/// What the service tells of the daemon when it is asked for its report.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Answer {
    /// The daemon answered; the text is its report, with each line ended by a newline.
    Answering(String),
    /// The daemon did not answer in time or at all; the text names its socket and the reason.
    Silent(String),
}

/// Asks the daemon at `socket` for its report. A daemon that does not answer in [`DAEMON_TIMEOUT`] is an answer too.
pub(crate) async fn answer(socket: &Path) -> Answer {
    let reason = match tokio::time::timeout(DAEMON_TIMEOUT, query(socket)).await {
        Ok(Ok(report)) => return Answer::Answering(report_text(&report)),
        Ok(Err(error)) => agent_runtime::process::error_chain(&error),
        Err(_elapsed) => format!("no answer within {DAEMON_TIMEOUT:?}"),
    };
    Answer::Silent(format!("daemon does not answer at {}: {reason}\n", socket.display()))
}

/// Asks the daemon at `socket` and writes its report to `out`. The exit status is success when the daemon answers,
/// whatever it says about a restart, and failure when it does not; the reason it does not is written too.
///
/// # Errors
/// [`HostctlError::Output`] when the report cannot be written.
pub(crate) async fn report(socket: &Path, out: &mut impl Write) -> Result<ExitCode, HostctlError> {
    let (exit, text) = match answer(socket).await {
        Answer::Answering(text) => (ExitCode::SUCCESS, text),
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
