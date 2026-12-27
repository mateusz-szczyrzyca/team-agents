//! `agent supervise --name NAME`: runs a configured supervisor loop on `supervisor.sock`.

mod run;
mod socket;
#[cfg(test)]
mod tests;

use std::{path::PathBuf, sync::Arc};

use agent_core::config::SupervisorName;
use agent_runtime::{control_tokens::SUPERVISORS_DIR, settings::Settings, store::Home};

use crate::commands::hostctl::{HostctlError, read_config};
use run::{HostNotifier, LoopError, NotImplementedRun, Sources};
use socket::{LinkError, read_token};

/// The arguments of `agent supervise`.
#[derive(Debug, clap::Args)]
pub(crate) struct SuperviseArgs {
    /// The supervisor to run: its `[supervisors.NAME]` table and its token under `AGENTS_HOME/supervisors/NAME`.
    #[arg(long, value_name = "NAME")]
    name: String,
    /// The `hostctl.toml` file whose socket carries the one notice to the human when the hourly limit holds the queue.
    #[arg(long, value_name = "FILE")]
    hostctl: PathBuf,
}

/// Why `agent supervise` could not run the supervisor.
#[derive(Debug, thiserror::Error)]
pub(crate) enum SuperviseError {
    /// The configuration file of the home could not be read.
    #[error("cannot read the configuration of the home")]
    Config(#[source] agent_runtime::settings::SettingsError),
    /// The home has no configuration file, so it has no supervisor to run.
    #[error("the home has no configuration; add [supervisors.{0}] to agents.toml")]
    NoConfig(String),
    /// The name is not the name of a configured supervisor.
    #[error("no supervisor named {0:?} is configured in [supervisors]")]
    Unknown(String),
    /// The name is not a valid supervisor name.
    #[error("{0:?} is not a supervisor name")]
    Name(String, #[source] agent_core::ids::InvalidName),
    /// The supervisor's token could not be read.
    #[error("cannot read the supervisor's token")]
    Token(#[source] LinkError),
    /// The host configuration could not be read.
    #[error("cannot read the host configuration {0:?}")]
    Hostctl(PathBuf, #[source] Box<HostctlError>),
    /// The runtime that drives the loop could not be built.
    #[error("cannot start the supervisor's runtime")]
    Runtime(#[source] std::io::Error),
    /// The loop ended with an error.
    #[error("the supervisor stopped")]
    Loop(#[source] LoopError),
}

/// Runs the supervisor named in `args` until it fails (at the first wake-up until item 1.2 builds the model run).
///
/// # Errors
/// [`SuperviseError`] when the configuration, token or host file cannot be read, or the loop fails.
pub(crate) fn execute(home: &Home, args: &SuperviseArgs) -> Result<(), SuperviseError> {
    let Some(config) = Settings::load_home_config_sync(home).map_err(SuperviseError::Config)? else {
        return Err(SuperviseError::NoConfig(args.name.clone()));
    };
    let name: SupervisorName = args
        .name
        .parse()
        .map_err(|e| SuperviseError::Name(args.name.clone(), e))?;
    let Some(sup) = config.supervisors().get(&name) else {
        return Err(SuperviseError::Unknown(args.name.clone()));
    };
    let hostctl = read_config(&args.hostctl).map_err(|e| SuperviseError::Hostctl(args.hostctl.clone(), Box::new(e)))?;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(SuperviseError::Runtime)?;
    rt.block_on(async {
        let dir = home.root().join(SUPERVISORS_DIR).join(name.as_str());
        let token = read_token(&dir).await.map_err(SuperviseError::Token)?;
        let sources = Sources {
            socket: home.supervisor_socket_file(),
            token,
            notifications: home.notifications_dir(),
        };
        let notifier = Arc::new(HostNotifier(hostctl.socket().to_path_buf()));
        run::supervise(sources, sup.wake_limits(), Arc::new(NotImplementedRun), notifier)
            .await
            .map_err(SuperviseError::Loop)
    })
}
