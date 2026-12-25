//! `agent resource run NAME -- COMMAND…`: runs a command with a shared device under the daemon's lock.

use std::io::{self, Write};
use std::path::PathBuf;

use agent_core::config::CheckName;
use agent_core::ids::TaskId;
use agent_core::protocol::{Client, Command, Reply, ResourceOutcome, ResourceRunRequest};
use agent_runtime::process::error_chain;

use super::gate::tail;
use super::status::kind_of;
use crate::client::{ClientError, Connection};

/// Exit status when the request is refused (`EX_TEMPFAIL`).
pub(crate) const REFUSED_STATUS: u8 = 75;
/// Exit status when the command exceeds `hold_minutes` (`timeout(1)`).
pub(crate) const TIMED_OUT_STATUS: u8 = 124;

/// Why `agent resource run` failed.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ResourceRunError {
    /// Socket or protocol failure.
    #[error(transparent)]
    Client(#[from] ClientError),
    /// Invoked outside any task worktree.
    #[error("not in a task's worktree ({directory:?}): run from the task's worktree")]
    NoTask {
        /// Working directory.
        directory: PathBuf,
    },
    /// Daemon returned an unexpected reply kind.
    #[error("the daemon answered with {kind}, not resource_run")]
    UnexpectedReply {
        /// Reply kind name.
        kind: &'static str,
    },
    /// Resource was undeclared, unusable, or wait expired.
    #[error("resource {name} was not used: {reason}")]
    Refused {
        /// Resource name.
        name: CheckName,
        /// Reason text.
        reason: String,
    },
    /// Command exceeded `hold_minutes` and was stopped.
    #[error("the command ran past the hold of resource {name}; output: {log:?}")]
    TimedOut {
        /// Resource name.
        name: CheckName,
        /// Log file path, if any.
        log: Option<PathBuf>,
    },
    /// Command exited non-zero.
    #[error("the command exited with code {code}; output: {log:?}")]
    Exited {
        /// Command exit code.
        code: i32,
        /// Log file path, if any.
        log: Option<PathBuf>,
    },
    /// Failed to write tail output.
    #[error("cannot write resource run output: {0}")]
    Output(#[source] io::Error),
}

impl ResourceRunError {
    /// CLI exit code: command's code, 124 on timeout, 75 on refusal, 1 otherwise.
    #[must_use]
    pub(crate) fn exit_code(&self) -> u8 {
        match self {
            Self::Refused { .. } | Self::Client(ClientError::Refused(_)) => REFUSED_STATUS,
            Self::TimedOut { .. } => TIMED_OUT_STATUS,
            Self::Exited { code, .. } => u8::try_from(*code).unwrap_or(1),
            Self::Client(_) | Self::NoTask { .. } | Self::UnexpectedReply { .. } | Self::Output(_) => 1,
        }
    }
}

/// Sends `Command::ResourceRun`, prints the log tail, and returns the outcome.
pub(crate) async fn resource_run(
    connection: &mut Connection,
    task: TaskId,
    name: CheckName,
    command: Vec<String>,
    out: &mut impl Write,
) -> Result<(), ResourceRunError> {
    let request = ResourceRunRequest {
        task,
        name: name.clone(),
        command,
    };
    let reply = connection
        .request_until_answered(Client::Cli, Command::ResourceRun(request))
        .await?;
    let Reply::ResourceRun { result } = reply else {
        return Err(ResourceRunError::UnexpectedReply { kind: kind_of(&reply) });
    };
    match result.outcome {
        ResourceOutcome::Refused { reason } => Err(ResourceRunError::Refused { name, reason }),
        ResourceOutcome::TimedOut => {
            let log = show_tail(out, result.log).await?;
            Err(ResourceRunError::TimedOut { name, log })
        }
        ResourceOutcome::Exited { code: 0 } => {
            show_tail(out, result.log).await?;
            Ok(())
        }
        ResourceOutcome::Exited { code } => {
            let log = show_tail(out, result.log).await?;
            Err(ResourceRunError::Exited { code, log })
        }
    }
}

/// Prints the last lines of `log` using the `agent gate` tail rule.
async fn show_tail(
    out: &mut impl Write,
    log: Option<agent_core::config::AbsolutePath>,
) -> Result<Option<PathBuf>, ResourceRunError> {
    let Some(log) = log else {
        return Ok(None);
    };
    let path = log.as_path().to_path_buf();
    match tail(&path).await {
        Ok(lines) => {
            for line in lines {
                writeln!(out, "{line}").map_err(ResourceRunError::Output)?;
            }
        }
        Err(error) => writeln!(out, "resource: cannot read {}: {}", path.display(), error_chain(&error))
            .map_err(ResourceRunError::Output)?,
    }
    out.flush().map_err(ResourceRunError::Output)?;
    Ok(Some(path))
}
