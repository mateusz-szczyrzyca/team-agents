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

/// What the daemon's answer comes to, as the report prints it.
#[derive(Debug)]
pub(crate) struct Answer {
    /// Whether the daemon answered its status request and its restart check.
    pub(crate) answering: bool,
    /// The lines of the report, each ended by a newline: what the daemon says, or why it does not say it.
    pub(crate) text: String,
}

/// Asks the daemon at `socket` for its report. A daemon that does not answer in time is an answer too, and its text
/// says why.
pub(crate) async fn answer(socket: &Path) -> Answer {
    match tokio::time::timeout(DAEMON_TIMEOUT, query(socket)).await {
        Ok(Ok(report)) => Answer {
            answering: true,
            text: report_text(&report),
        },
        Ok(Err(error)) => Answer {
            answering: false,
            text: not_answering(socket, &agent_runtime::process::error_chain(&error)),
        },
        Err(_elapsed) => Answer {
            answering: false,
            text: not_answering(socket, &format!("no answer within {DAEMON_TIMEOUT:?}")),
        },
    }
}

/// Asks the daemon at `socket` and writes its report to `out`. The exit status is success when the daemon answers,
/// whatever it says about a restart, and failure when it does not; the reason it does not is written too.
///
/// # Errors
/// [`HostctlError::Output`] when the report cannot be written.
pub(crate) async fn report(socket: &Path, out: &mut impl Write) -> Result<ExitCode, HostctlError> {
    let answer = answer(socket).await;
    out.write_all(answer.text.as_bytes()).map_err(HostctlError::Output)?;
    out.flush().map_err(HostctlError::Output)?;
    Ok(if answer.answering {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

/// The text of a report that cannot be had: the daemon does not answer, and `reason` says why.
fn not_answering(socket: &Path, reason: &str) -> String {
    format!("daemon does not answer at {}: {reason}\n", socket.display())
}

/// The lines of the report of a daemon that answers.
fn report_text(report: &DaemonReport) -> String {
    let mut lines = vec![daemon_line(report.versions.as_ref())];
    if report.blockers.is_empty() {
        lines.push("nothing would be cut".to_owned());
    }
    lines.extend(report.blockers.iter().map(restart_check::line));
    let mut text = String::new();
    for line in &lines {
        text.push_str(line);
        text.push('\n');
    }
    text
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
