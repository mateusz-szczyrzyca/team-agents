//! `agent hostctl`: the host side of the supervisor. `status` asks the daemon of the configured `AGENTS_HOME` what it is
//! and what a restart would cut now; `serve` runs the service that answers the verbs on a private socket. Both read the
//! configuration `hostctl.toml` that the human writes.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use agent_core::hostctl::{HostConfig, HostConfigError, RestartMode};

mod audit;
mod auth;
mod client;
pub(crate) mod notify;
pub(crate) mod serve;
pub(crate) mod status;

pub(crate) use client::supervisor_token;

/// The exit status of a request that is refused for now: `EX_TEMPFAIL`, 75.
pub(crate) const EXIT_REFUSED: u8 = 75;

#[cfg(test)]
mod tests;

/// The verbs of `agent hostctl`.
#[derive(Debug, clap::Subcommand)]
pub(crate) enum HostctlVerb {
    /// Asks the daemon of the configuration's `AGENTS_HOME` for its versions and for what a restart would cut now; exits
    /// 0 when the daemon answers or is alive but busy, 1 when it is silent.
    Status(StatusArgs),
    /// Serves the configuration's socket, one request at a time, until the service is stopped.
    Serve {
        /// The configuration file, `hostctl.toml`: the socket to serve and the `AGENTS_HOME` of the daemon.
        #[arg(long, value_name = "FILE")]
        config: PathBuf,
    },
    /// Sends a notification to the service and prints its answer; exits 0 when it is done, 75 when the hourly limit or
    /// a request already running in the service refuses it for now, 1 when it failed.
    Notify(NotifyArgs),
    /// Asks the service to restart the daemon's units once no blocker would be cut, or at once when the daemon does not
    /// answer, and prints its answer; exits 0 when it is done, 75 when it is refused for now (blockers still there, the
    /// hourly limit, or a request already running in the service), 1 when it failed.
    Restart(RestartArgs),
    /// Asks the service to rebuild the image from `origin/main` and restart the daemon on it, and prints its answer; exits
    /// 0 when it is done, 75 when it is refused for now (a dirty clone, the hourly limit, blockers still there, or a
    /// request already running in the service), 1 when it failed.
    Rebuild(RebuildArgs),
    /// Asks the service for the host report and prints it; exits 0 when done, 75 when refused for now (a host request
    /// already running in the service), 1 when it failed.
    Host(HostArgs),
}

/// The arguments of `agent hostctl host`.
#[derive(Debug, clap::Args)]
pub(crate) struct HostArgs {
    /// The configuration file, `hostctl.toml`, whose socket the service listens on.
    #[arg(long, value_name = "FILE")]
    config: PathBuf,
    /// The socket of the service, instead of the one the configuration names.
    #[arg(long, value_name = "PATH")]
    socket: Option<PathBuf>,
}

/// The arguments of `agent hostctl rebuild`.
#[derive(Debug, clap::Args)]
pub(crate) struct RebuildArgs {
    /// The configuration file, `hostctl.toml`, whose socket the service listens on and whose wait the answer allows.
    #[arg(long, value_name = "FILE")]
    config: PathBuf,
    /// Restarts at once after the build, without waiting for the blockers to clear; the configuration must allow it
    /// (`allow_force`).
    #[arg(long)]
    force: bool,
    /// The socket of the service, instead of the one the configuration names.
    #[arg(long, value_name = "PATH")]
    socket: Option<PathBuf>,
}

/// The arguments of `agent hostctl restart`.
#[derive(Debug, clap::Args)]
pub(crate) struct RestartArgs {
    /// The configuration file, `hostctl.toml`, whose socket the service listens on and whose wait the answer allows.
    #[arg(long, value_name = "FILE")]
    config: PathBuf,
    /// The socket of the service, instead of the one the configuration names.
    #[arg(long, value_name = "PATH")]
    socket: Option<PathBuf>,
    /// Restarts at once, without waiting for the blockers to clear; the configuration must allow it (`allow_force`).
    #[arg(long)]
    force: bool,
}

/// The arguments of `agent hostctl notify`.
#[derive(Debug, clap::Args)]
pub(crate) struct NotifyArgs {
    /// The configuration file, `hostctl.toml`, whose socket the service listens on.
    #[arg(long, value_name = "FILE")]
    config: PathBuf,
    /// The socket of the service, instead of the one the configuration names.
    #[arg(long, value_name = "PATH")]
    socket: Option<PathBuf>,
    /// The title: one line of at most 120 characters.
    #[arg(long, value_name = "TITLE")]
    title: String,
    /// The text: plain text of at most 8192 bytes.
    #[arg(long, value_name = "TEXT")]
    text: String,
}

/// The arguments of `agent hostctl status`.
#[derive(Debug, clap::Args)]
pub(crate) struct StatusArgs {
    /// The configuration file, `hostctl.toml`, that names the `AGENTS_HOME` of the daemon.
    #[arg(long, value_name = "FILE")]
    config: PathBuf,
}

/// Why `agent hostctl` could not do its work. A daemon that does not answer is not an error: it is reported as the answer.
#[derive(Debug, thiserror::Error)]
pub(crate) enum HostctlError {
    /// A client credential could not be loaded safely.
    #[error(transparent)]
    Authentication(#[from] auth::AuthError),
    /// The configuration file cannot be read.
    #[error("cannot read the hostctl configuration {path:?}")]
    Read {
        /// The file.
        path: PathBuf,
        /// What the operating system said.
        #[source]
        source: io::Error,
    },
    /// The configuration file is not a valid `hostctl.toml`.
    #[error("invalid hostctl configuration {path:?}")]
    Parse {
        /// The file.
        path: PathBuf,
        /// What is wrong with it, with the key that is.
        #[source]
        source: HostConfigError,
    },
    /// The runtime that asks the daemon cannot be built.
    #[error("cannot start the runtime that asks the daemon")]
    Runtime(#[source] io::Error),
    /// The report cannot be written.
    #[error("cannot write the report")]
    Output(#[source] io::Error),
    /// The service stopped because it could not serve its socket.
    #[error("the hostctl service stopped")]
    Serve(#[source] serve::ServeError),
    /// The request could not be sent to the service, or no answer came. The variant keeps its name, which the tests of
    /// `commands/hostctl/tests.rs` match; the message covers every request the client sends.
    #[error("cannot send the request to the hostctl service")]
    Notify(#[source] notify::NotifyError),
    /// `agent hostctl host` ran with no credential to ask with: no host token in the `AGENTS_HOME` (the host service
    /// has not made one yet) and no supervisor directory either.
    #[error(
        "no host credential: the host service has not written hostctl.token in the AGENTS_HOME, and no \
         AGENT_SUPERVISOR_DIR is set"
    )]
    NoHostCredential,
}

/// Carries out `verb`, writing its report to `out`, and gives the exit status it earns.
///
/// # Errors
/// [`HostctlError`] when the configuration cannot be read or is invalid, when the runtime cannot be built and when the
/// report cannot be written.
pub(crate) fn execute(verb: HostctlVerb, out: &mut impl Write) -> Result<ExitCode, HostctlError> {
    if let Some(result) = client::execute(&verb, out) {
        return result;
    }
    match verb {
        HostctlVerb::Status(args) => {
            let config = read_config(&args.config)?;
            let socket = config.agents_home().join(status::SOCKET_FILE);
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(HostctlError::Runtime)?;
            runtime.block_on(status::report(&socket, out))
        }
        HostctlVerb::Serve { config } => {
            let config = read_config(&config)?;
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(HostctlError::Runtime)?;
            // The service's tracing lines go to stderr, which its journal keeps, at `info` and above.
            let log = tracing_subscriber::fmt()
                .with_writer(io::stderr)
                .with_max_level(tracing::Level::INFO)
                .finish();
            tracing::subscriber::with_default(log, || runtime.block_on(serve::run(&config)))
                .map_err(HostctlError::Serve)?;
            Ok(ExitCode::SUCCESS)
        }
        HostctlVerb::Restart(args) => {
            let config = read_config(&args.config)?;
            let socket = args.socket.unwrap_or_else(|| config.socket().to_owned());
            let mode = if args.force {
                RestartMode::Force
            } else {
                RestartMode::Wait
            };
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(HostctlError::Runtime)?;
            let from = serve::restart::FROM;
            runtime.block_on(serve::restart::send(&socket, mode, config.wait_minutes(), from, out))
        }
        HostctlVerb::Rebuild(args) => {
            let config = read_config(&args.config)?;
            let socket = args.socket.unwrap_or_else(|| config.socket().to_owned());
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(HostctlError::Runtime)?;
            let mode = if args.force {
                RestartMode::Force
            } else {
                RestartMode::Wait
            };
            runtime.block_on(serve::rebuild::send(&socket, mode, config.wait_minutes(), out))
        }
        HostctlVerb::Notify(args) => {
            let config = read_config(&args.config)?;
            let socket = args.socket.unwrap_or_else(|| config.socket().to_owned());
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(HostctlError::Runtime)?;
            runtime.block_on(notify::send(
                &socket,
                &args.title,
                &args.text,
                out,
                notify::ANSWER_TIMEOUT,
            ))
        }
        HostctlVerb::Host(_) => Err(HostctlError::NoHostCredential),
    }
}

/// Asks the service at `socket` for the daemon's status, writing its answer to `out`; 0 when the daemon answered, 1
/// when it did not.
///
/// # Errors
/// [`HostctlError::Notify`] when the request cannot be sent or no reply comes, [`HostctlError::Output`] when the answer
/// cannot be written.
pub(crate) async fn status_daemon(socket: &Path, out: &mut impl Write) -> Result<ExitCode, HostctlError> {
    status::send(socket, out).await
}

/// Asks the service at `socket` for the daemon's status with the supervisor `token`, writing its answer to `out`.
///
/// # Errors
/// [`HostctlError::Notify`] when the request cannot be sent or no reply comes, [`HostctlError::Output`] when the answer
/// cannot be written.
pub(crate) async fn status_daemon_authenticated(
    socket: &Path,
    token: &agent_core::protocol::ControlToken,
    out: &mut impl Write,
) -> Result<ExitCode, HostctlError> {
    status::send_authenticated(socket, token, out).await
}

/// Asks the service at `socket` to restart the daemon's units in wait mode, naming `from` as the requester in its
/// log and notice, and writes its answer to `out`.
///
/// # Errors
/// [`HostctlError::Notify`] when the request cannot be sent or no reply comes, [`HostctlError::Output`] when the answer
/// cannot be written.
pub(crate) async fn restart_daemon(
    socket: &Path,
    wait_minutes: u32,
    from: &str,
    out: &mut impl Write,
) -> Result<ExitCode, HostctlError> {
    serve::restart::send(socket, RestartMode::Wait, wait_minutes, from, out).await
}

/// Asks the service at `socket` to restart the daemon's units in wait mode with the supervisor `token`, naming `from` as
/// the requester in its log and notice, and writes its answer to `out`.
///
/// # Errors
/// [`HostctlError::Notify`] when the request cannot be sent or no reply comes, [`HostctlError::Output`] when the answer
/// cannot be written.
pub(crate) async fn restart_daemon_authenticated(
    socket: &Path,
    wait_minutes: u32,
    from: &str,
    token: &agent_core::protocol::ControlToken,
    out: &mut impl Write,
) -> Result<ExitCode, HostctlError> {
    serve::restart::send_authenticated(socket, RestartMode::Wait, wait_minutes, from, token, out).await
}

/// Reads the configuration at `path`. The runtime directory of the session is taken from `XDG_RUNTIME_DIR`, for a
/// socket path written with `%t`.
///
/// # Errors
/// [`HostctlError::Read`] when the file cannot be read, [`HostctlError::Parse`] when it is not a valid configuration.
pub(crate) fn read_config(path: &Path) -> Result<HostConfig, HostctlError> {
    let text = std::fs::read_to_string(path).map_err(|source| HostctlError::Read {
        path: path.to_owned(),
        source,
    })?;
    let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
    HostConfig::from_toml_str(&text, runtime_dir.as_deref()).map_err(|source| HostctlError::Parse {
        path: path.to_owned(),
        source,
    })
}
