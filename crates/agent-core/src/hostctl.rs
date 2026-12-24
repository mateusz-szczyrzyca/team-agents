//! The configuration, the requests and the replies of `agent hostctl`: the host service that carries out a fixed set
//! of verbs for a sandboxed supervisor. Pure: no I/O here; the service and its client are in the `agent` crate.

use std::path::{Path, PathBuf};

use serde::Deserialize;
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
    /// The socket path starts with `%t`, and the runtime directory is not known.
    #[error("the socket path {socket:?} starts with %t, and the runtime directory is not set")]
    NoRuntimeDir {
        /// The socket path as the file has it.
        socket: String,
    },
    /// A command that must run has no word in it.
    #[error("{key} names no command: give the program and its arguments")]
    EmptyCommand {
        /// The key of the empty list.
        key: &'static str,
    },
    /// `wait_minutes` is zero, so `restart` would never wait for the blockers to clear.
    #[error("wait_minutes must be at least 1")]
    NoWaitTime,
}

impl HostConfig {
    /// Reads a configuration from the text of `hostctl.toml`. A socket path that starts with `%t` is taken from
    /// `runtime_dir`, the runtime directory of the session.
    ///
    /// # Errors
    /// [`HostConfigError::Parse`] when the text is not a valid configuration, [`HostConfigError::NoRuntimeDir`] when
    /// the socket path needs the runtime directory and there is none, [`HostConfigError::EmptyCommand`] and
    /// [`HostConfigError::NoWaitTime`] for the values that could not work.
    pub fn from_toml_str(text: &str, runtime_dir: Option<&Path>) -> Result<Self, HostConfigError> {
        let raw: RawHostConfig = toml::from_str(text).map_err(|source| HostConfigError::Parse { source })?;
        let socket = expand_runtime_dir(&raw.socket, runtime_dir)?;
        if raw.build.is_empty() {
            return Err(HostConfigError::EmptyCommand { key: "build" });
        }
        if raw.notify.is_empty() {
            return Err(HostConfigError::EmptyCommand { key: "notify" });
        }
        if raw.wait_minutes == 0 {
            return Err(HostConfigError::NoWaitTime);
        }
        Ok(Self {
            socket,
            agents_home: raw.agents_home,
            units: raw.units,
            clone: raw.clone,
            image: raw.image,
            build: raw.build,
            notify: raw.notify,
            wait_minutes: raw.wait_minutes,
            restarts_per_hour: raw.restarts_per_hour,
            allow_force: raw.allow_force,
        })
    }
}

/// Replaces a leading `%t` in a socket path with the runtime directory; any other path is taken as it is.
fn expand_runtime_dir(socket: &str, runtime_dir: Option<&Path>) -> Result<PathBuf, HostConfigError> {
    let Some(rest) = socket.strip_prefix("%t") else {
        return Ok(PathBuf::from(socket));
    };
    let dir = runtime_dir.ok_or_else(|| HostConfigError::NoRuntimeDir {
        socket: socket.to_owned(),
    })?;
    Ok(dir.join(rest.trim_start_matches('/')))
}

/// The keys of `hostctl.toml` as the file has them; [`HostConfig::from_toml_str`] checks them into a [`HostConfig`].
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawHostConfig {
    /// The socket path, with `%t` for the runtime directory at its start.
    socket: String,
    /// The `AGENTS_HOME` whose `agent.sock` and `control.token` the service uses.
    agents_home: PathBuf,
    /// The units that `restart` restarts, in this order.
    units: Vec<String>,
    /// The clone that `rebuild` updates; it must be clean.
    clone: PathBuf,
    /// The image name.
    image: String,
    /// The build command.
    build: Vec<String>,
    /// The notify command.
    notify: Vec<String>,
    /// The minutes `restart` waits for the blockers to clear.
    wait_minutes: u32,
    /// The restarts admitted an hour.
    restarts_per_hour: u32,
    /// Whether `restart --force` is accepted.
    allow_force: bool,
}
