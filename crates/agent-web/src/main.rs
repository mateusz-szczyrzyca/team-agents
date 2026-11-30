//! The `agent-web` dashboard: a web view of the `agent` daemon (see `docs/architecture.md`).
//!
//! The serve subcommand reads the configuration from `AGENTS_HOME`.
#![forbid(unsafe_code)]

use std::ffi::OsString;
use std::io::{self, Write};
use std::process::ExitCode;

use agent_core::config::{AbsolutePath, InvalidValue};
use agent_core::local_time::Zone;
use agent_runtime::store::{HOME_VARIABLE, Home};
use clap::{CommandFactory, Parser, Subcommand};
use time::{OffsetDateTime, UtcOffset};

/// Exit status of a command line that clap refuses: its own convention for usage errors.
const USAGE_ERROR: u8 = 2;

/// The command line of `agent-web`.
#[derive(Debug, Parser)]
#[command(name = "agent-web", version, about = "Dashboard of the agent daemon")]
struct Cli {
    /// Optional dashboard command; no command prints help.
    #[command(subcommand)]
    command: Option<Command>,
}

/// Operations supported by the dashboard binary.
#[derive(Debug, Subcommand)]
enum Command {
    /// Serve the read-only dashboard using `AGENTS_HOME` and `[web] listen`.
    Serve,
}

/// Why the dashboard command could not finish.
#[derive(thiserror::Error)]
enum OutputError {
    /// Standard output or standard error refused the text (a closed pipe, a full disk).
    #[error("cannot write the output of agent-web")]
    Write(#[source] io::Error),
    /// The home variable is missing or not UTF-8.
    #[error("cannot read AGENTS_HOME")]
    HomeEnvironment(#[source] std::env::VarError),
    /// The home variable does not name an absolute path.
    #[error("invalid AGENTS_HOME")]
    HomePath(#[source] InvalidValue),
    /// The async runtime cannot start.
    #[error("cannot start the dashboard runtime")]
    Runtime(#[source] io::Error),
    /// Configuration, binding or serving failed.
    #[error(transparent)]
    Serve(#[from] agent_web::server::ServeError),
}

// Result's termination reporter uses Debug, so include the complete human-readable cause chain.
impl std::fmt::Debug for OutputError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{self}")?;
        let mut source = std::error::Error::source(self);
        while let Some(error) = source {
            write!(formatter, ": {error}")?;
            source = error.source();
        }
        Ok(())
    }
}

/// Runs `agent-web` with the command line `args` (the program name first), writing to `out` and `err`.
///
/// # Errors
/// Returns an output, environment, runtime or server error when the command cannot finish.
fn run<I, T>(args: I, out: &mut impl Write, err: &mut impl Write) -> Result<ExitCode, OutputError>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let code = match Cli::try_parse_from(args) {
        Ok(Cli {
            command: Some(Command::Serve),
        }) => {
            let value = std::env::var(HOME_VARIABLE).map_err(OutputError::HomeEnvironment)?;
            let root: AbsolutePath = value.parse().map_err(OutputError::HomePath)?;
            // The system's zone is read before the runtime exists: `time` refuses it to a process with more threads.
            let zone = system_zone();
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(OutputError::Runtime)?;
            runtime.block_on(agent_web::server::serve_in(&Home::new(&root), zone))?;
            ExitCode::SUCCESS
        }
        Ok(Cli { command: None }) => {
            write_text(out, &Cli::command().render_help().to_string())?;
            ExitCode::SUCCESS
        }
        // `--version` and `--help` arrive here too, as "errors" meant for stdout.
        Err(answer) if !answer.use_stderr() => {
            write_text(out, &answer.render().to_string())?;
            ExitCode::SUCCESS
        }
        Err(refusal) => {
            write_text(err, &refusal.render().to_string())?;
            ExitCode::from(USAGE_ERROR)
        }
    };
    Ok(code)
}

/// The offset the system has at `at`; `None` when the system cannot tell, which shows the moment as UTC.
fn system_offset_at(at: OffsetDateTime) -> Option<UtcOffset> {
    // A failure is the specified fallback of `Zone::Lookup`, which marks the time as UTC; the reason is not kept.
    UtcOffset::local_offset_at(at).ok()
}

/// A lookup for a machine whose zone cannot be read: every moment is shown in UTC, marked.
const fn unknown_offset_at(_at: OffsetDateTime) -> Option<UtcOffset> {
    None
}

/// The zone of the machine, in which the pages show their times.
fn system_zone() -> Zone {
    if time::util::refresh_tz().is_some() {
        Zone::Lookup(system_offset_at)
    } else {
        Zone::Lookup(unknown_offset_at)
    }
}

/// Writes all of `text` to `to` and flushes it.
///
/// # Errors
/// [`OutputError::Write`] when `to` refuses the text.
fn write_text(to: &mut impl Write, text: &str) -> Result<(), OutputError> {
    to.write_all(text.as_bytes()).map_err(OutputError::Write)?;
    to.flush().map_err(OutputError::Write)
}

fn main() -> Result<ExitCode, OutputError> {
    run(std::env::args_os(), &mut io::stdout().lock(), &mut io::stderr().lock())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs `agent-web` with `args` and returns its exit status, standard output and standard error.
    fn agent_web(args: &[&str]) -> (ExitCode, String, String) {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = run(
            std::iter::once("agent-web").chain(args.iter().copied()),
            &mut out,
            &mut err,
        )
        .unwrap();
        (code, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
    }

    /// A writer that refuses every write, like a closed pipe.
    struct ClosedPipe;

    impl Write for ClosedPipe {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::Error::from(io::ErrorKind::BrokenPipe))
        }

        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::from(io::ErrorKind::BrokenPipe))
        }
    }

    #[test]
    fn version_prints_the_name_and_the_package_version_on_stdout() {
        let (code, out, err) = agent_web(&["--version"]);

        assert_eq!(code, ExitCode::SUCCESS);
        assert_eq!(out, format!("agent-web {}\n", env!("CARGO_PKG_VERSION")));
        assert_eq!(err, "");
    }

    #[test]
    fn help_goes_to_stdout_and_succeeds() {
        let (code, out, err) = agent_web(&["--help"]);

        assert_eq!(code, ExitCode::SUCCESS);
        assert!(out.starts_with("Dashboard of the agent daemon\n"), "{out}");
        assert!(out.contains("Usage: agent-web"), "{out}");
        assert_eq!(err, "");
    }

    #[test]
    fn no_arguments_print_the_help_and_succeed() {
        let (code, out, err) = agent_web(&[]);

        assert_eq!(code, ExitCode::SUCCESS);
        assert!(out.contains("Usage: agent-web"), "{out}");
        assert_eq!(err, "");
    }

    #[test]
    fn an_unknown_argument_is_refused_on_stderr_with_status_2() {
        let (code, out, err) = agent_web(&["--bogus"]);

        assert_eq!(code, ExitCode::from(2));
        assert_eq!(out, "");
        assert!(err.contains("unexpected argument '--bogus'"), "{err}");
    }

    #[test]
    fn a_closed_stdout_is_an_error_not_a_panic() {
        let result = run(["agent-web", "--version"], &mut ClosedPipe, &mut Vec::new());

        assert!(matches!(result, Err(OutputError::Write(e)) if e.kind() == io::ErrorKind::BrokenPipe));
    }

    #[test]
    fn a_closed_stderr_is_an_error_not_a_panic() {
        let result = run(["agent-web", "--bogus"], &mut Vec::new(), &mut ClosedPipe);

        assert!(matches!(result, Err(OutputError::Write(e)) if e.kind() == io::ErrorKind::BrokenPipe));
    }
}
