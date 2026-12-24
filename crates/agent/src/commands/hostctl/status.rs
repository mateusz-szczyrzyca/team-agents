//! The status verb: what the daemon is, and what a restart of it would cut now. A daemon that does not answer is an
//! answer too, so the status of a host without a daemon is still a status.

use std::path::Path;

use agent_core::protocol::{Client, Command, Reply, Versions};

use super::HostctlError;
use crate::client::{ClientError, Connection};
use crate::commands::restart_check;

/// Asks the daemon of `home` what it is and what a restart would cut, and gives the text the client prints.
///
/// # Errors
/// [`HostctlError::Daemon`] when the daemon answers but the request fails, and [`HostctlError::UnexpectedReply`] when
/// it answers with another reply.
pub(super) async fn report(home: &Path) -> Result<String, HostctlError> {
    let socket = home.join("agent.sock");
    let mut connection = match Connection::connect(&socket).await {
        Ok(connection) => connection,
        Err(ClientError::NotRunning { .. }) => {
            return Ok(format!("daemon: not answering on {}", socket.display()));
        }
        Err(source) => {
            return Ok(format!(
                "daemon: not answering on {}: {}",
                socket.display(),
                super::serve::describe(&source)
            ));
        }
    };
    let versions = describe_versions(connection.daemon_versions());
    let reply = connection
        .request(Client::Cli, Command::RestartCheck)
        .await
        .map_err(|source| HostctlError::Daemon {
            path: socket.clone(),
            source,
        })?;
    let Reply::RestartCheck { blockers } = reply else {
        return Err(HostctlError::UnexpectedReply { path: socket });
    };
    let mut text = versions;
    if blockers.is_empty() {
        text.push_str("\nrestart: nothing would be cut");
    } else {
        text.push_str("\nrestart: would cut");
        for blocker in &blockers {
            text.push('\n');
            text.push_str(&restart_check::line(blocker));
        }
    }
    Ok(text)
}

/// The versions line of the daemon, or a note that it did not report them.
fn describe_versions(versions: Option<&Versions>) -> String {
    match versions {
        Some(versions) => format!(
            "daemon: agent {}, agent-core {}, agent-runtime {}, agent-web {}",
            versions.agent, versions.agent_core, versions.agent_runtime, versions.agent_web
        ),
        None => "daemon: answering, its versions are not reported".to_owned(),
    }
}
