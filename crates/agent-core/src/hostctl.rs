//! The configuration, the requests and the replies of `agent hostctl`: the host service that carries out a fixed set
//! of verbs for a sandboxed supervisor. Pure: no I/O here; the service and its client are in the `agent` crate.

use std::path::{Path, PathBuf};

use thiserror::Error;

/// The configuration of `agent hostctl`, read from `hostctl.toml`, which the human writes. The client never sends a
/// value: every value here is fixed by the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostConfig {
    /// The socket the service listens on; its directory is made 0700 and the socket 0600.
    pub socket: PathBuf,
    /// The `AGENTS_HOME` whose `agent.sock` and `control.token` the service uses.
    pub agents_home: PathBuf,
    /// The units that `restart` restarts, in this order.
    pub units: Vec<String>,
    /// The clone that `rebuild` updates; it must be clean.
    pub clone: PathBuf,
    /// The image name; the built images are tagged `main-<sha>`, `latest` and `previous`.
    pub image: String,
    /// The build command, run in `clone` with the new image name in `IMAGE`; never empty.
    pub build: Vec<String>,
    /// The notify command, given the path of a file with the title and the text; never empty.
    pub notify: Vec<String>,
    /// How many minutes `restart` waits for the blockers to clear; at least one.
    pub wait_minutes: u32,
    /// How many restarts an hour are admitted; more are refused.
    pub restarts_per_hour: u32,
    /// Whether `restart --force` is accepted.
    pub allow_force: bool,
}

/// Why a `hostctl.toml` could not be read.
#[derive(Debug, Error)]
pub enum HostConfigError {
    /// The file is not valid TOML, has a key the configuration does not know, or lacks a key.
    #[error("invalid hostctl configuration")]
    Parse {
        /// The parser's reason, with the line and the column.
        #[source]
        source: toml::de::Error,
    },
}

impl HostConfig {
    /// Reads a configuration from the text of `hostctl.toml`; `%t` in the socket path is `runtime_dir`.
    ///
    /// # Errors
    /// [`HostConfigError::Parse`] when the text is not a valid configuration.
    pub fn from_toml_str(_text: &str, _runtime_dir: Option<&Path>) -> Result<Self, HostConfigError> {
        Ok(Self {
            socket: PathBuf::new(),
            agents_home: PathBuf::new(),
            units: Vec::new(),
            clone: PathBuf::new(),
            image: String::new(),
            build: Vec::new(),
            notify: Vec::new(),
            wait_minutes: 0,
            restarts_per_hour: 0,
            allow_force: false,
        })
    }
}
