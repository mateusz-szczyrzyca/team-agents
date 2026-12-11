//! `agent sandbox-exec --rules <file> -- <program> <args>`: restricts this process according to a `sandbox-rules.json`
//! file and replaces itself with `<program>`.
//!
//! Dispatched on the main thread before any tokio runtime is created, because Linux Landlock restricts only the calling
//! thread and `exec` replaces the single-threaded process image.

use std::ffi::{OsStr, OsString};
use std::io::{self, Write};
use std::path::PathBuf;
#[cfg(unix)]
use std::process::Command;

use agent_runtime::sandbox::{
    RulesError, SANDBOX_UNAVAILABLE_EXIT, STRIPPED_DBUS_ENV, SandboxApplyError, SandboxRules, SandboxUnavailableError,
    apply, decide, probe_kernel,
};
use clap::Args;
use thiserror::Error;

/// The arguments of `agent sandbox-exec`.
#[derive(Debug, Args)]
pub(crate) struct SandboxExecArgs {
    /// Path to the JSON rules file (`sandbox-rules.json`).
    #[arg(long, value_name = "FILE")]
    pub(crate) rules: PathBuf,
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
    /// No program was provided after `--`.
    #[error("sandbox-exec requires a program to execute")]
    MissingProgram,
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
    /// `1` for rules, apply, output, or exec failures.
    #[must_use]
    pub(crate) const fn exit_code(&self) -> u8 {
        match self {
            Self::Unavailable(_) => SANDBOX_UNAVAILABLE_EXIT,
            Self::MissingProgram | Self::Rules(_) | Self::Apply(_) | Self::Output(_) | Self::Exec { .. } => 1,
        }
    }
}

/// Reads `args.rules`, enforces the sandbox on this thread, writes the status line to `err`, and replaces this process
/// with `args.command` with `DBUS_SESSION_BUS_ADDRESS` removed.
///
/// # Errors
/// [`SandboxExecError`] if the rules are invalid, the host cannot enforce the sandbox, Landlock setup fails, `err`
/// cannot be written, or `exec` fails.
pub(crate) fn run(args: &SandboxExecArgs, err: &mut impl Write) -> Result<(), SandboxExecError> {
    let Some((program, program_args)) = args.command.split_first() else {
        return Err(SandboxExecError::MissingProgram);
    };
    let rules = SandboxRules::from_file(&args.rules)?;
    let plan = decide(&rules, probe_kernel())?;
    apply(&rules, &plan)?;
    writeln!(err, "{}", plan.status_line()).map_err(SandboxExecError::Output)?;
    err.flush().map_err(SandboxExecError::Output)?;
    exec_program(program, program_args)
}

/// Replaces the current process with `program` and `args`, with [`STRIPPED_DBUS_ENV`] removed.
#[cfg(unix)]
fn exec_program(program: &OsStr, args: &[OsString]) -> Result<(), SandboxExecError> {
    use std::os::unix::process::CommandExt;

    let source = Command::new(program)
        .args(args)
        .env_remove(STRIPPED_DBUS_ENV)
        .env_remove(agent_runtime::verification::VERIFY_DIAGNOSTICS)
        .exec();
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
