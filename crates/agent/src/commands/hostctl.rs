//! `agent hostctl`: a service on the host that carries out a fixed set of verbs for a sandboxed supervisor, and the
//! client that asks it. The service reads its configuration once; what a client sends changes nothing but the verb.

mod client;
mod notify;
mod serve;
mod status;
#[cfg(test)]
mod tests;

use std::io;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use agent_core::hostctl::{HostConfig, HostConfigError, HostOutcome, HostRequest};
use clap::Subcommand;
use thiserror::Error;

/// The exit status of a request the service refused for now (another one runs, or a limit is reached): `EX_TEMPFAIL`.
pub(crate) const REFUSED: u8 = 75;

/// The exit status of a request that failed, or of a client that could not reach the service.
pub(crate) const FAILED: u8 = 1;

/// The commands of `agent hostctl`.
#[derive(Debug, Subcommand)]
pub(crate) enum HostctlCommand {
    /// Runs the service on the socket of its configuration; it answers its clients one request at a time.
    Serve(ServeArgs),
    /// Asks the service what the daemon is and what a restart would cut now.
    Status(StatusArgs),
    /// Asks the service to notify the human: the title and the text go to a file, whose path the notify command gets.
    Notify(NotifyArgs),
}

/// The arguments of `agent hostctl serve`.
#[derive(Debug, clap::Args)]
pub(crate) struct ServeArgs {
    /// The `hostctl.toml` the service reads; the service reads it once, when it starts.
    #[arg(long, value_name = "FILE")]
    config: PathBuf,
}

/// Where a client finds the service: its configuration, or the socket itself.
#[derive(Debug, clap::Args)]
pub(crate) struct Target {
    /// The `hostctl.toml` whose socket the client uses, unless `--socket` is given.
    #[arg(long, value_name = "FILE")]
    config: Option<PathBuf>,
    /// The socket of the service, instead of the one of the configuration.
    #[arg(long, value_name = "PATH")]
    socket: Option<PathBuf>,
    /// Who asks, as free text; the service logs it.
    #[arg(long, value_name = "TEXT", default_value = "")]
    from: String,
}

/// The arguments of `agent hostctl status`.
#[derive(Debug, clap::Args)]
pub(crate) struct StatusArgs {
    /// Where the service is.
    #[command(flatten)]
    target: Target,
}

/// The arguments of `agent hostctl notify`.
#[derive(Debug, clap::Args)]
pub(crate) struct NotifyArgs {
    /// Where the service is.
    #[command(flatten)]
    target: Target,
    /// The title: one line of at most 120 characters.
    #[arg(long, value_name = "TEXT")]
    title: String,
    /// The text: at most 8 KiB.
    #[arg(long, value_name = "TEXT")]
    text: String,
}

/// Why an `agent hostctl` command failed.
#[derive(Debug, Error)]
pub(crate) enum HostctlError {
    /// The configuration file cannot be read.
    #[error("cannot read the hostctl configuration {path:?}")]
    ReadConfig {
        /// The configuration file.
        path: PathBuf,
        /// The reason the read failed.
        #[source]
        source: io::Error,
    },
    /// The configuration file is not a valid configuration.
    #[error("the hostctl configuration {path:?} is not valid")]
    Config {
        /// The configuration file.
        path: PathBuf,
        /// What is wrong with it.
        #[source]
        source: HostConfigError,
    },
    /// The client was given neither a configuration nor a socket.
    #[error("give the hostctl configuration with --config, or the socket with --socket")]
    NoTarget,
    /// The socket's directory cannot be made private.
    #[error("cannot prepare the directory {path:?} of the hostctl socket")]
    PrepareDirectory {
        /// The directory.
        path: PathBuf,
        /// The reason the directory could not be prepared.
        #[source]
        source: io::Error,
    },
    /// A file that is not a socket is where the service must put its socket; it is not removed.
    #[error("{path:?} exists and is not a socket; the service does not remove it")]
    NotASocket {
        /// The path.
        path: PathBuf,
    },
    /// The socket cannot be bound.
    #[error("cannot bind the hostctl socket {path:?}")]
    Bind {
        /// The socket.
        path: PathBuf,
        /// The reason the bind failed.
        #[source]
        source: io::Error,
    },
    /// A connection to the socket cannot be accepted.
    #[error("cannot accept a connection on the hostctl socket")]
    Accept {
        /// The reason the accept failed.
        #[source]
        source: io::Error,
    },
    /// The log of the service cannot be written.
    #[error("cannot write the hostctl log {path:?}")]
    Log {
        /// The log file.
        path: PathBuf,
        /// The reason the write failed.
        #[source]
        source: io::Error,
    },
    /// The client cannot reach the service.
    #[error("the hostctl service does not answer on {path:?}")]
    Connect {
        /// The socket.
        path: PathBuf,
        /// The reason the connection failed.
        #[source]
        source: io::Error,
    },
    /// The client waited too long for the service to connect.
    #[error("the hostctl service did not accept a connection on {path:?} in time")]
    ConnectTimeout {
        /// The socket.
        path: PathBuf,
    },
    /// The client could not send its request or read the answer.
    #[error("the exchange with the hostctl service on {path:?} failed")]
    Exchange {
        /// The socket.
        path: PathBuf,
        /// The reason the exchange failed.
        #[source]
        source: io::Error,
    },
    /// The client waited too long for the answer.
    #[error("the hostctl service did not answer on {path:?} in time")]
    AnswerTimeout {
        /// The socket.
        path: PathBuf,
    },
    /// The request cannot be written as JSON.
    #[error("cannot encode the hostctl request")]
    Encode {
        /// The reason the encoding failed.
        #[source]
        source: serde_json::Error,
    },
    /// The answer is not a reply of the service.
    #[error("the hostctl service sent an answer that is not a reply")]
    BadReply {
        /// The reason the answer was not read.
        #[source]
        source: serde_json::Error,
    },
    /// The daemon answers, but the request for its blockers fails.
    #[error("the daemon on {path:?} did not answer the restart check")]
    Daemon {
        /// The daemon's socket.
        path: PathBuf,
        /// The reason the request failed.
        #[source]
        source: crate::client::ClientError,
    },
    /// The daemon answers the restart check with a reply of another kind.
    #[error("the daemon on {path:?} answered the restart check with another reply")]
    UnexpectedReply {
        /// The daemon's socket.
        path: PathBuf,
    },
    /// The clock is before the Unix epoch, so a file cannot be named after it.
    #[error("the system clock is before the Unix epoch")]
    Clock {
        /// The reason the time is not known.
        #[source]
        source: std::time::SystemTimeError,
    },
    /// A notification file cannot be written.
    #[error("cannot write the notification file {path:?}")]
    WriteNotification {
        /// The file.
        path: PathBuf,
        /// The reason the write failed.
        #[source]
        source: io::Error,
    },
    /// The notify command has no program.
    #[error("the notify command of the hostctl configuration names no program")]
    NoNotifyCommand,
    /// The notify command cannot be started.
    #[error("cannot start the notify command {program:?}")]
    NotifySpawn {
        /// The program.
        program: String,
        /// The reason it did not start.
        #[source]
        source: io::Error,
    },
    /// The notify command did not finish in time; it is killed.
    #[error("the notify command {program:?} did not finish in time")]
    NotifyTimeout {
        /// The program.
        program: String,
    },
    /// The notify command failed.
    #[error("the notify command {program:?} failed with {code:?}")]
    NotifyFailed {
        /// The program.
        program: String,
        /// Its exit status, when it has one.
        code: Option<i32>,
    },
    /// The log of the service cannot be set up.
    #[error("cannot set up the logging of the hostctl service")]
    Tracing {
        /// The reason the subscriber was not installed.
        #[source]
        source: tracing::subscriber::SetGlobalDefaultError,
    },
}

/// Carries out an `agent hostctl` command and gives its exit status: the service's own for a client, success for
/// `serve` when it stops.
///
/// # Errors
/// [`HostctlError`] when the configuration cannot be read, the service cannot run, or the client cannot reach it.
pub(crate) async fn run(command: HostctlCommand, out: &mut impl io::Write) -> Result<ExitCode, HostctlError> {
    match command {
        HostctlCommand::Serve(args) => {
            serve::serve(&args.config).await?;
            Ok(ExitCode::SUCCESS)
        }
        HostctlCommand::Status(args) => {
            let request = HostRequest::Status {
                from: args.target.from.clone(),
            };
            exchange(&args.target, &request, out).await
        }
        HostctlCommand::Notify(args) => {
            let request = HostRequest::Notify {
                title: args.title,
                text: args.text,
                from: args.target.from.clone(),
            };
            exchange(&args.target, &request, out).await
        }
    }
}

/// Sends `request` to the service that `target` names, prints its answer and gives the exit status of the answer.
async fn exchange(target: &Target, request: &HostRequest, out: &mut impl io::Write) -> Result<ExitCode, HostctlError> {
    let socket = socket_of(target)?;
    let reply = client::send(&socket, request).await?;
    writeln!(out, "{}", reply.text).map_err(|source| HostctlError::Exchange {
        path: socket.clone(),
        source,
    })?;
    Ok(exit_code_of(reply.outcome))
}

/// The exit status of a reply: 0 when carried out, [`REFUSED`] when refused for now, [`FAILED`] when it failed.
fn exit_code_of(outcome: HostOutcome) -> ExitCode {
    match outcome {
        HostOutcome::Done => ExitCode::SUCCESS,
        HostOutcome::Refused => ExitCode::from(REFUSED),
        HostOutcome::Failed => ExitCode::from(FAILED),
    }
}

/// The socket a client talks to: the one it was given, or the one of its configuration.
fn socket_of(target: &Target) -> Result<PathBuf, HostctlError> {
    if let Some(socket) = &target.socket {
        return Ok(socket.clone());
    }
    let Some(path) = &target.config else {
        return Err(HostctlError::NoTarget);
    };
    Ok(read_config(path)?.socket)
}

/// Reads the configuration at `path`, with the runtime directory of the session for `%t` in its socket path.
///
/// # Errors
/// [`HostctlError::ReadConfig`] when the file cannot be read, [`HostctlError::Config`] when it is not valid.
pub(crate) fn read_config(path: &Path) -> Result<HostConfig, HostctlError> {
    let text = std::fs::read_to_string(path).map_err(|source| HostctlError::ReadConfig {
        path: path.to_path_buf(),
        source,
    })?;
    let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
    HostConfig::from_toml_str(&text, runtime_dir.as_deref()).map_err(|source| HostctlError::Config {
        path: path.to_path_buf(),
        source,
    })
}
