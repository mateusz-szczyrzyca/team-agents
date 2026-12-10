//! Unwired board and capability-check handlers for the later hosted bus.

use std::ffi::OsString;
use std::io::{self, Write};
use std::path::Path;
use std::process::ExitCode;

use agent_core::board_done::{Verdict, board_done_verdict};
use agent_core::state::GateRecord;
use agent_runtime::git::trusted::reads::{ReadError, TrustedGitRead};
use agent_runtime::process::error_chain;

use super::{Answer, BoardDoneCheckError, NO_STATUS};

/// Why the narrow Git adapter refused a call.
#[derive(Debug, thiserror::Error)]
pub(crate) enum AdapterError {
    /// Only the bus's exact capability revision query is allowed.
    #[error("unsupported hosted-bus git arguments")]
    Arguments,
    /// The caller is outside its independently recorded worktree.
    #[error("hosted-bus git working directory does not match its task")]
    WorkingDirectory,
    /// The trusted reader could not establish the commit.
    #[error(transparent)]
    Read(#[from] ReadError),
    /// The result could not be written.
    #[error("cannot write hosted-bus git result")]
    Output(#[source] io::Error),
}

/// Answers from a protected gate record and a trusted reader; inspection failure must be exit 3.
///
/// # Errors
/// Returns [`BoardDoneCheckError::Output`] when the answer cannot be written.
#[cfg_attr(not(test), expect(dead_code, reason = "wired to the hosted bus in part 1.1d"))]
pub(crate) async fn run(
    reader: &TrustedGitRead,
    gate: Option<&GateRecord>,
    out: &mut impl Write,
) -> Result<ExitCode, BoardDoneCheckError> {
    let answer = match reader.inspect().await {
        Ok(worktree) => match board_done_verdict(&worktree, gate) {
            Verdict::Yes => Answer::Yes,
            no @ Verdict::No { .. } => Answer::No(no.message()),
        },
        Err(problem) => Answer::No(format!(
            "cannot inspect the recorded worktree: {}",
            error_chain(&problem)
        )),
    };
    match answer {
        Answer::Yes => Ok(ExitCode::SUCCESS),
        Answer::No(line) => {
            writeln!(out, "{line}").map_err(BoardDoneCheckError::Output)?;
            Ok(ExitCode::from(NO_STATUS))
        }
    }
}

/// Implements only the existing bus capability query; executable installation belongs to part 1.1d.
///
/// # Errors
/// Returns [`AdapterError`] for mismatched arguments or working directory, failed reads or output.
#[cfg_attr(not(test), expect(dead_code, reason = "wired to the hosted bus in part 1.1d"))]
pub(crate) async fn head_adapter(
    reader: &TrustedGitRead,
    cwd: &Path,
    arguments: &[OsString],
    out: &mut impl Write,
) -> Result<(), AdapterError> {
    if arguments != ["rev-parse", "--verify", "HEAD^{commit}"] {
        return Err(AdapterError::Arguments);
    }
    if cwd != reader.worktree() {
        return Err(AdapterError::WorkingDirectory);
    }
    writeln!(out, "{}", reader.head().await?).map_err(AdapterError::Output)
}

#[cfg(test)]
mod tests;
