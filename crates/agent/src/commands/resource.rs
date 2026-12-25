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
    #[error("not in a task's worktree ({0:?}): run from the task's worktree")]
    NoTask(PathBuf),
    /// Daemon returned an unexpected reply kind.
    #[error("the daemon answered with {0}, not resource_run")]
    UnexpectedReply(&'static str),
    /// Resource was undeclared, unusable, or wait expired.
    #[error("resource {0} was not used: {1}")]
    Refused(CheckName, String),
    /// Command exceeded `hold_minutes` and was stopped.
    #[error("the command ran past the hold of resource {0}; output: {1:?}")]
    TimedOut(CheckName, Option<PathBuf>),
    /// Command exited non-zero.
    #[error("the command exited with code {0}; output: {1:?}")]
    Exited(i32, Option<PathBuf>),
    /// Failed to write tail output.
    #[error("cannot write resource run output: {0}")]
    Output(#[source] io::Error),
}

impl ResourceRunError {
    /// CLI exit code: command's code, 124 on timeout, 75 on refusal, 1 otherwise.
    #[must_use]
    pub(crate) fn exit_code(&self) -> u8 {
        match self {
            Self::Refused(..) | Self::Client(ClientError::Refused(_)) => REFUSED_STATUS,
            Self::TimedOut(..) => TIMED_OUT_STATUS,
            Self::Exited(code, _) => u8::try_from(*code).unwrap_or(1),
            Self::Client(_) | Self::NoTask(_) | Self::UnexpectedReply(_) | Self::Output(_) => 1,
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
        return Err(ResourceRunError::UnexpectedReply(kind_of(&reply)));
    };
    if let ResourceOutcome::Refused { reason } = result.outcome {
        return Err(ResourceRunError::Refused(name, reason));
    }
    let log = show_tail(out, result.log).await?;
    match result.outcome {
        ResourceOutcome::TimedOut => Err(ResourceRunError::TimedOut(name, log)),
        ResourceOutcome::Exited { code: 0 } => Ok(()),
        ResourceOutcome::Exited { code } => Err(ResourceRunError::Exited(code, log)),
        ResourceOutcome::Refused { reason } => Err(ResourceRunError::Refused(name, reason)),
    }
}

/// Prints the last lines of `log` using the `agent gate` tail rule.
async fn show_tail(
    out: &mut impl Write,
    log: Option<agent_core::config::AbsolutePath>,
) -> Result<Option<PathBuf>, ResourceRunError> {
    let Some(log) = log else { return Ok(None) };
    let path = log.as_path().to_path_buf();
    match tail(&path).await {
        Ok(lines) => {
            for line in lines {
                writeln!(out, "{line}").map_err(ResourceRunError::Output)?;
            }
        }
        Err(error) => {
            writeln!(out, "resource: cannot read {}: {}", path.display(), error_chain(&error))
                .map_err(ResourceRunError::Output)?;
        }
    }
    out.flush().map_err(ResourceRunError::Output)?;
    Ok(Some(path))
}
