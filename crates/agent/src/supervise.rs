//! `agent supervise --name NAME`: the loop of a configured supervisor. It subscribes to the daemon's supervisor socket,
//! collects the events that wake the supervisor, and starts a model run for them within its limits.

mod run;
mod socket;

#[cfg(test)]
mod tests;

use std::path::PathBuf;
use std::sync::Arc;

use agent_core::config::SupervisorName;
use agent_runtime::control_tokens::SUPERVISORS_DIR;
use agent_runtime::settings::{Settings, SettingsError};
use agent_runtime::store::Home;

use run::{HostNotifier, LoopError, NotImplementedRun, Sources};
use socket::{LinkError, read_token};

use crate::commands::hostctl::{HostctlError, read_config};

/// The arguments of `agent supervise`.
#[derive(Debug, clap::Args)]
pub(crate) struct SuperviseArgs {
    /// The supervisor to run: its `[supervisors.NAME]` table and its token under `AGENTS_HOME/supervisors/NAME`.
    #[arg(long, value_name = "NAME")]
    name: String,
    /// The configuration file, `hostctl.toml`, whose socket carries the one notice to the human when the hourly limit
    /// holds the queue back.
    #[arg(long, value_name = "FILE")]
    hostctl: PathBuf,
}

/// Why `agent supervise` could not run the supervisor.
#[derive(Debug, thiserror::Error)]
pub(crate) enum SuperviseError {
    /// The configuration file of the home could not be read.
    #[error("cannot read the configuration of the home")]
    Config(#[source] SettingsError),
    /// The home has no configuration file, so it has no supervisor to run.
    #[error("the home has no configuration; add [supervisors.{name}] to agents.toml")]
    NoConfig {
        /// The supervisor that was asked for.
        name: String,
    },
    /// The name is not the name of a configured supervisor.
    #[error("no supervisor named {name:?} is configured in [supervisors]")]
    Unknown {
        /// The name that was asked for.
        name: String,
    },
    /// The name is not a valid supervisor name.
    #[error("{name:?} is not a supervisor name")]
    Name {
        /// The name that was asked for.
        name: String,
        /// Why the name is refused.
        #[source]
        source: agent_core::ids::InvalidName,
    },
    /// The supervisor's token could not be read.
    #[error("cannot read the supervisor's token")]
    Token(#[source] LinkError),
    /// The host configuration could not be read.
    #[error("cannot read the host configuration {path:?}")]
    Hostctl {
        /// The file that was read.
        path: PathBuf,
        /// Why it could not be read.
        #[source]
        source: Box<HostctlError>,
    },
    /// The runtime that drives the loop could not be built.
    #[error("cannot start the supervisor's runtime")]
    Runtime(#[source] std::io::Error),
    /// The loop ended with an error.
    #[error("the supervisor stopped")]
    Loop(#[source] LoopError),
}

/// Carries out `agent supervise`: runs the loop of the supervisor named in `args` until it fails. The model run is
/// not built yet, so the loop stops at its first wake-up with the reason.
///
/// # Errors
/// [`SuperviseError`] when the configuration, the token or the host file cannot be read, or the loop fails.
pub(crate) fn execute(home: &Home, args: &SuperviseArgs) -> Result<(), SuperviseError> {
    let config = Settings::load_home_config_sync(home)
        .map_err(SuperviseError::Config)?
        .ok_or_else(|| SuperviseError::NoConfig {
            name: args.name.clone(),
        })?;
    let name: SupervisorName = args.name.parse().map_err(|source| SuperviseError::Name {
        name: args.name.clone(),
        source,
    })?;
    let supervisor = config.supervisors().get(&name).ok_or_else(|| SuperviseError::Unknown {
        name: args.name.clone(),
    })?;
    let limits = supervisor.wake_limits();
    let token_dir = home.root().join(SUPERVISORS_DIR).join(name.as_str());
    let hostctl = read_config(&args.hostctl).map_err(|source| SuperviseError::Hostctl {
        path: args.hostctl.clone(),
        source: Box::new(source),
    })?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(SuperviseError::Runtime)?;
    runtime.block_on(async {
        let token = read_token(&token_dir).await.map_err(SuperviseError::Token)?;
        let sources = Sources {
            socket: home.supervisor_socket_file(),
            token,
            notifications: home.notifications_dir(),
        };
        let notifier = HostNotifier {
            socket: hostctl.socket().to_path_buf(),
        };
        run::supervise(sources, limits, Arc::new(NotImplementedRun), Arc::new(notifier))
            .await
            .map_err(SuperviseError::Loop)
    })
}
