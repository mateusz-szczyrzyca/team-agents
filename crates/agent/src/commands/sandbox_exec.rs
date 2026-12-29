//! `agent sandbox-exec [--cgroup <dir>] [--rules <file>] -- <program> <args>`: optionally joins a cgroup v2 directory,
//! restricts this process according to a `sandbox-rules.json` file when given, and replaces itself with `<program>`.
//!
//! Dispatched on the main thread before any tokio runtime is created, because Linux Landlock restricts only the calling
//! thread and `exec` replaces the single-threaded process image.

use std::ffi::{OsStr, OsString};
use std::io::{self, Read, Write};
use std::path::PathBuf;
#[cfg(unix)]
use std::process::Command;

use agent_runtime::cgroup::{CgroupJoinError, OomScoreAdjOutcome, join_self};
use agent_runtime::sandbox::{
    RulesError, SANDBOX_UNAVAILABLE_EXIT, STRIPPED_DBUS_ENV, SandboxApplyError, SandboxRules, SandboxUnavailableError,
    apply, decide, probe_kernel,
};
use clap::Args;
use thiserror::Error;

/// The arguments of `agent sandbox-exec`.
#[derive(Debug, Args)]
pub(crate) struct SandboxExecArgs {
    /// Path to the JSON rules file (`sandbox-rules.json`); optional when `--cgroup` is given.
    #[arg(long, value_name = "FILE", required_unless_present = "cgroup")]
    pub(crate) rules: Option<PathBuf>,
    /// Path to the run's cgroup directory to join before applying rules or executing the program.
    #[arg(long, value_name = "DIR")]
    pub(crate) cgroup: Option<PathBuf>,
    /// Program to replace this process with, followed by its arguments.
    #[arg(
        required = true,
        trailing_var_arg = true,
        allow_hyphen_values = true,
        value_name = "PROGRAM [ARGS...]"
    )]
    pub(crate) command: Vec<OsString>,
}

/// Why `agent sandbox-exec` refused to run or failed to `exec` the program.
#[derive(Debug, Error)]
pub(crate) enum SandboxExecError {
    /// Reading the private carrying-credential handover failed.
    #[error("cannot read room credential handover")]
    CredentialRead(#[source] io::Error),
    /// The bounded handover contains invalid credential bytes.
    #[error("invalid room credential handover")]
    CredentialFormat,
    /// No program was provided after `--`.
    #[error("sandbox-exec requires a program to execute")]
    MissingProgram,
    /// Neither `--rules` nor `--cgroup` was provided.
    #[error("sandbox-exec requires --rules or --cgroup")]
    MissingMode,
    /// Joining the requested run cgroup failed before applying rules or executing the program.
    #[error(transparent)]
    CgroupJoin(#[from] CgroupJoinError),
    /// The rules file could not be read or failed validation.
    #[error(transparent)]
    Rules(#[from] RulesError),
    /// The host OS or kernel lacks the Landlock level required by the rules file.
    #[error(transparent)]
    Unavailable(#[from] SandboxUnavailableError),
    /// Applying the Landlock ruleset failed.
    #[error(transparent)]
    Apply(#[from] SandboxApplyError),
    /// Writing or flushing the `sandbox:` status line on stderr failed.
    #[error("cannot write sandbox status line")]
    Output(#[source] io::Error),
    /// Replacing the current process with the target program failed.
    #[error("cannot exec {program:?}")]
    Exec {
        /// The program that could not be executed.
        program: OsString,
        /// Underlying OS error from `exec`.
        #[source]
        source: io::Error,
    },
}

impl SandboxExecError {
    /// Exit status for this error: [`SANDBOX_UNAVAILABLE_EXIT`] when the host cannot enforce the requested sandbox,
    /// `1` for cgroup join, rules, apply, output, or exec failures.
    #[must_use]
    pub(crate) const fn exit_code(&self) -> u8 {
        match self {
            Self::Unavailable(_) => SANDBOX_UNAVAILABLE_EXIT,
            Self::CredentialRead(_)
            | Self::CredentialFormat
            | Self::MissingProgram
            | Self::MissingMode
            | Self::CgroupJoin(_)
            | Self::Rules(_)
            | Self::Apply(_)
            | Self::Output(_)
            | Self::Exec { .. } => 1,
        }
    }
}

/// Joins `args.cgroup` (when given), enforces `args.rules` on this thread and writes the status line to `err` (when
/// given), and replaces this process with `args.command` with `DBUS_SESSION_BUS_ADDRESS` removed.
///
/// # Errors
/// [`SandboxExecError`] if no program or mode is given, joining the cgroup fails, the rules are invalid, the host
/// cannot enforce the sandbox, Landlock setup fails, `err` cannot be written, or `exec` fails.
pub(crate) fn run(args: &SandboxExecArgs, err: &mut impl Write) -> Result<(), SandboxExecError> {
    let Some((program, program_args)) = args.command.split_first() else {
        return Err(SandboxExecError::MissingProgram);
    };
    if args.cgroup.is_none() && args.rules.is_none() {
        return Err(SandboxExecError::MissingMode);
    }
    if let Some(cgroup_dir) = &args.cgroup
        && let OomScoreAdjOutcome::Failed(oom_err) = join_self(cgroup_dir)?
    {
        write_oom_warning(err, &oom_err)?;
    }
    if let Some(rules_path) = &args.rules {
        let rules = SandboxRules::from_file(rules_path)?;
        let plan = decide(&rules, probe_kernel())?;
        apply(&rules, &plan)?;
        writeln!(err, "{}", plan.status_line()).map_err(SandboxExecError::Output)?;
        err.flush().map_err(SandboxExecError::Output)?;
    }
    exec_program(program, program_args)
}

/// Writes a warning line with the full cause chain when raising `oom_score_adj` fails.
fn write_oom_warning(err: &mut impl Write, error: &dyn std::error::Error) -> Result<(), SandboxExecError> {
    write!(err, "cgroup: cannot raise oom_score_adj: {error}").map_err(SandboxExecError::Output)?;
    let mut current = error.source();
    while let Some(source) = current {
        write!(err, ": {source}").map_err(SandboxExecError::Output)?;
        current = source.source();
    }
    writeln!(err).map_err(SandboxExecError::Output)?;
    err.flush().map_err(SandboxExecError::Output)
}

/// Replaces the current process with `program` and `args`, with [`STRIPPED_DBUS_ENV`] removed.
#[cfg(unix)]
fn exec_program(program: &OsStr, args: &[OsString]) -> Result<(), SandboxExecError> {
    use std::os::unix::process::CommandExt;

    use crate::environment::{ROOM_TURN_FROM_STDIN_VARIABLE, ROOM_TURN_VARIABLE};
    let credential = if std::env::var_os(ROOM_TURN_FROM_STDIN_VARIABLE).is_some() {
        room_credential(io::stdin().lock())?
    } else {
        None
    };
    let mut command = Command::new(program);
    command
        .args(args)
        .env_remove(STRIPPED_DBUS_ENV)
        .env_remove(agent_runtime::verification::VERIFY_DIAGNOSTICS)
        .env_remove(ROOM_TURN_FROM_STDIN_VARIABLE)
        .env_remove(ROOM_TURN_VARIABLE);
    if let Some(credential) = credential {
        command.env(ROOM_TURN_VARIABLE, credential);
    }
    let source = command.exec();
    Err(SandboxExecError::Exec {
        program: program.to_os_string(),
        source,
    })
}

/// Non-Unix fallback: Landlock is Linux-only so `decide` refuses before reaching this path.
#[cfg(not(unix))]
fn exec_program(_program: &OsStr, _args: &[OsString]) -> Result<(), SandboxExecError> {
    Err(SandboxExecError::Unavailable(SandboxUnavailableError::UnsupportedOs))
}

/// Reads a bounded credential without including its bytes in any error.
fn room_credential(input: impl Read) -> Result<Option<OsString>, SandboxExecError> {
    /// Maximum bytes accepted from the private pipe, bounding allocation before validation.
    const LIMIT: u16 = 4096;
    let mut bytes = Vec::new();
    input
        .take(u64::from(LIMIT) + 1)
        .read_to_end(&mut bytes)
        .map_err(SandboxExecError::CredentialRead)?;
    if bytes.is_empty() {
        return Ok(None);
    }
    if bytes.len() > usize::from(LIMIT) || !bytes.iter().all(u8::is_ascii_graphic) {
        return Err(SandboxExecError::CredentialFormat);
    }
    let text: String = bytes.into_iter().map(char::from).collect();
    Ok(Some(OsString::from(text)))
}
#[cfg(test)]
mod tests;
