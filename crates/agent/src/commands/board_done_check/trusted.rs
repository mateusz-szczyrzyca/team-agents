//! Board and capability checks using independently recorded Git identities.

use std::ffi::OsString;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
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
    /// The working directory could not be resolved to its physical path to compare with the worktree.
    #[error("cannot resolve hosted-bus git working directory {path:?}")]
    Directory {
        /// The directory as the caller named it.
        path: PathBuf,
        /// Filesystem failure of the resolution.
        source: io::Error,
    },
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
pub(crate) async fn run(
    reader: &TrustedGitRead,
    gate: Option<&GateRecord>,
    out: &mut impl Write,
) -> Result<ExitCode, BoardDoneCheckError> {
    let answer = answer(reader, gate).await;
    match answer {
        Answer::Yes => Ok(ExitCode::SUCCESS),
        Answer::No(line) => {
            writeln!(out, "{line}").map_err(BoardDoneCheckError::Output)?;
            Ok(ExitCode::from(NO_STATUS))
        }
    }
}

/// Judges a recorded checkout without executing its repository configuration.
pub(crate) async fn answer(reader: &TrustedGitRead, gate: Option<&GateRecord>) -> Answer {
    match reader.inspect().await {
        Ok(worktree) => match board_done_verdict(&worktree, gate) {
            Verdict::Yes => Answer::Yes,
            no @ Verdict::No { .. } => Answer::No(no.message()),
        },
        Err(problem) => Answer::No(format!(
            "cannot inspect the recorded worktree: {}",
            error_chain(&problem)
        )),
    }
}

/// Implements only the existing bus capability query; executable installation belongs to part 1.1d.
///
/// # Errors
/// Returns [`AdapterError`] for mismatched arguments or working directory, failed reads or output.
pub(crate) async fn head_adapter(
    reader: &TrustedGitRead,
    cwd: &Path,
    arguments: &[OsString],
    out: &mut impl Write,
) -> Result<(), AdapterError> {
    if arguments != ["rev-parse", "--verify", "HEAD^{commit}"] {
        return Err(AdapterError::Arguments);
    }
    // The worktree is recorded by its physical path; a link the operator chose to reach it is resolved, not refused.
    let physical = cwd.canonicalize().map_err(|source| AdapterError::Directory {
        path: cwd.to_owned(),
        source,
    })?;
    if physical != reader.worktree() {
        return Err(AdapterError::WorkingDirectory);
    }
    writeln!(out, "{}", reader.head().await?).map_err(AdapterError::Output)
}

#[cfg(test)]
mod tests;
