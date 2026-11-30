//! What the pages read from the home on each request: the settings and the state, never written and never locked.

use std::path::PathBuf;

use agent_core::config::Config;
use agent_core::local_time::Zone;
use agent_core::state::{InvalidTimestamp, MAX_STATE_BYTES, State, StateError, Timestamp};
use agent_runtime::settings::{Settings, SettingsError};
use agent_runtime::store::Home;
use agent_runtime::text_file::{TextFileError, read_text_file};

/// The facts of one request, read once so that a page is drawn from one moment of the home.
pub(crate) struct Facts {
    /// What `agents.toml` says.
    pub(crate) config: Config,
    /// The state the daemon last wrote.
    pub(crate) state: State,
    /// The moment the facts were read.
    pub(crate) now: Timestamp,
    /// Where the times of the pages are shown.
    pub(crate) zone: Zone,
}

/// Why the facts of a request cannot be read.
#[derive(Debug, thiserror::Error)]
pub(crate) enum FactsError {
    /// The configuration or the secrets are missing or invalid.
    #[error("cannot load the settings")]
    Settings(#[source] Box<SettingsError>),
    /// The state file cannot be read.
    #[error("cannot read the state file {path:?}")]
    Read {
        /// The state file.
        path: PathBuf,
        /// Why it was refused.
        source: TextFileError,
    },
    /// The state file is not a valid state.
    #[error("the state file {path:?} is not a valid state")]
    Invalid {
        /// The state file.
        path: PathBuf,
        /// What is wrong with it.
        source: StateError,
    },
    /// The parsing of the state did not finish.
    #[error("the state parser stopped")]
    Parser(#[source] tokio::task::JoinError),
    /// The clock shows a moment the state cannot hold.
    #[error("the clock shows a moment the harness cannot keep")]
    Clock(#[source] InvalidTimestamp),
}

impl Facts {
    /// Reads the settings and the state of `home`; a home without a state file has the empty state.
    ///
    /// # Errors
    /// [`FactsError`] for settings that cannot be loaded, a state file that cannot be read or is invalid, a parser that
    /// did not finish, or a clock outside the years a timestamp holds.
    pub(crate) async fn load(home: &Home, zone: Zone) -> Result<Self, FactsError> {
        let settings = Settings::load(home)
            .await
            .map_err(|source| FactsError::Settings(Box::new(source)))?;
        let path = home.state_file();
        let text = read_text_file(&path, MAX_STATE_BYTES)
            .await
            .map_err(|source| FactsError::Read {
                path: path.clone(),
                source,
            })?;
        let state = match text {
            None => State::new(),
            Some(file) => tokio::task::spawn_blocking(move || State::from_json(&file.text))
                .await
                .map_err(FactsError::Parser)?
                .map_err(|source| FactsError::Invalid { path, source })?,
        };
        let now = Timestamp::from_utc(time::UtcDateTime::now()).map_err(FactsError::Clock)?;
        Ok(Self {
            config: settings.config,
            state,
            now,
            zone,
        })
    }
}
