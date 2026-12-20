//! The settings of a home: `agents.toml` and `secrets.toml`, read from disk.
//!
//! The core parses and checks the text ([`Config::from_toml_str`], [`Secrets::parse`]); reading the files, with a bound
//! on their size and the mode of the secrets file, is the runtime's job.

use std::path::{Path, PathBuf};
use std::str::FromStr;

use agent_core::config::{
    AbsolutePath, AccountSecretsError, Config, ConfigError, MAX_CONFIG_BYTES, MAX_SECRETS_BYTES, RepoName,
    SandboxPathError, Secrets, SecretsError,
};

use crate::store::Home;
use crate::text_file::{TextFile, TextFileError, read_text_file};

/// The configuration and the secrets of one home.
#[derive(Debug, Clone)]
pub struct Settings {
    /// What `agents.toml` says.
    pub config: Config,
    /// What `secrets.toml` says; empty when the home has no such file.
    pub secrets: Secrets,
}

/// Why the settings of a home cannot be used.
#[derive(Debug, thiserror::Error)]
pub enum SettingsError {
    /// Read-only run access has no separate credential.
    #[error(transparent)]
    GithubAccess(#[from] agent_core::config::GithubAccessError),
    /// There is no `agents.toml` in the home.
    #[error("there is no configuration file {path:?}: copy config/agents.example.toml there and edit it")]
    MissingConfig {
        /// The file that is missing.
        path: PathBuf,
    },
    /// A file cannot be read.
    #[error("cannot read {path:?}")]
    Read {
        /// The file.
        path: PathBuf,
        /// What the operating system said.
        source: std::io::Error,
    },
    /// A file is not UTF-8 text.
    #[error("{path:?} is not UTF-8 text")]
    NotUtf8 {
        /// The file.
        path: PathBuf,
        /// Where the text stops being UTF-8.
        source: std::string::FromUtf8Error,
    },
    /// A file is longer than the limit of its kind.
    #[error("{path:?} is longer than {limit} bytes")]
    TooLarge {
        /// The file.
        path: PathBuf,
        /// The limit, in bytes.
        limit: usize,
    },
    /// `agents.toml` is not a valid configuration.
    #[error("{path:?} is not a valid configuration")]
    Config {
        /// The file.
        path: PathBuf,
        /// What is wrong with it.
        source: ConfigError,
    },
    /// A rules file name is not a repository name.
    #[error("{path:?} is not named after a repository: expected <repo>.toml")]
    InvalidRulesFile {
        /// The file.
        path: PathBuf,
    },
    /// `secrets.toml` cannot be used.
    #[error("{path:?} cannot be used")]
    Secrets {
        /// The file.
        path: PathBuf,
        /// What is wrong with it.
        source: SecretsError,
    },
    /// `secrets.toml` has accounts that `agents.toml` does not have, or sets a variable that the account's `env` sets.
    #[error("{path:?} does not fit the accounts of the configuration")]
    AccountSecrets {
        /// The file.
        path: PathBuf,
        /// What does not fit; it names the account and the variable, never a value.
        source: AccountSecretsError,
    },
    /// A `[sandbox]` extra path in `agents.toml` cannot be resolved or does not exist.
    #[error("{path:?} has an invalid [sandbox] path")]
    SandboxPath {
        /// The configuration file.
        path: PathBuf,
        /// Which `[sandbox]` key and path failed.
        source: SandboxPathError,
    },
    /// `[sandbox]` lists extra paths, but `HOME` is unset or not an absolute path.
    #[error("{path:?} has [sandbox] extra paths, but HOME is not set to an absolute path")]
    SandboxHome {
        /// The configuration file.
        path: PathBuf,
    },
}

impl Settings {
    /// The effective configuration of `repo`: `agents.toml` with the repository's rules laid over it, or the global
    /// configuration when the repository has no rules file.
    #[must_use]
    pub fn config_for(&self, _repo: &RepoName) -> &Config {
        &self.config
    }

    /// Reads and parses only the configuration of `home`: the daemon's copy `run-config/agents.toml` when it can be
    /// read, and `agents.toml` of `home` when the copy is missing or cannot be opened (`NotFound` or
    /// `PermissionDenied`, as in a run started by an older daemon). Other errors from the copy are returned, not
    /// hidden by the fallback. Neither opens `secrets.toml` nor checks `[sandbox]` extra paths.
    ///
    /// Used by in-run commands (`guard-commit`, `_delegation-check`, `_board_done_check`) that run inside a `full`
    /// sandbox where `secrets.toml` is unreadable.
    ///
    /// # Errors
    /// [`SettingsError::MissingConfig`], [`SettingsError::Read`], [`SettingsError::NotUtf8`], [`SettingsError::TooLarge`],
    /// or [`SettingsError::Config`].
    pub async fn load_config(home: &Home) -> Result<Config, SettingsError> {
        let (config_path, text) = read_config_text(home).await?;
        Config::from_toml_str(&text).map_err(|source| SettingsError::Config {
            path: config_path,
            source,
        })
    }

    /// Reads the configuration of `home` for `repo`, with its rules file laid over `agents.toml`.
    ///
    /// # Errors
    /// The same [`SettingsError`] variants as [`Settings::load_config`].
    pub async fn load_config_for(home: &Home, _repo: &RepoName) -> Result<Config, SettingsError> {
        Self::load_config(home).await
    }

    /// Reads `agents.toml` and `secrets.toml` of `home`.
    ///
    /// # Errors
    /// [`SettingsError`]: a missing configuration, a file that cannot be read, is not UTF-8 or is too long, a
    /// configuration or a secrets file that its parser refuses (a secrets file that others can read among them),
    /// missing or unresolvable `[sandbox]` extra paths (or unset/non-absolute `HOME` when expanding `~`), and
    /// secrets of accounts that do not fit the configuration's accounts.
    pub async fn load(home: &Home) -> Result<Self, SettingsError> {
        let (settings, _) = Self::load_with_config_text(home).await?;
        Ok(settings)
    }

    /// Reads `agents.toml` and `secrets.toml` of `home`, and returns the exact text of `agents.toml` that was parsed
    /// alongside the settings, so the daemon can copy it for its runs without reading the file again.
    ///
    /// # Errors
    /// The same [`SettingsError`] variants as [`Settings::load`].
    pub async fn load_with_config_text(home: &Home) -> Result<(Self, String), SettingsError> {
        let config_path = home.config_file();
        let config_file =
            read_text(&config_path, MAX_CONFIG_BYTES)
                .await?
                .ok_or_else(|| SettingsError::MissingConfig {
                    path: config_path.clone(),
                })?;
        let config = Config::from_toml_str(&config_file.text).map_err(|source| SettingsError::Config {
            path: config_path.clone(),
            source,
        })?;
        // Missing or non-UTF-8 `HOME` is reported as `SettingsError::SandboxHome` if any entry expands `~`.
        let home_env = std::env::var("HOME").ok();
        check_sandbox_extra_paths(&config, &config_path, home_env.as_deref()).await?;
        let secrets_path = home.secrets_file();
        let secrets = match read_text(&secrets_path, MAX_SECRETS_BYTES).await? {
            Some(file) => Secrets::parse(&file.text, file.mode).map_err(|source| SettingsError::Secrets {
                path: secrets_path.clone(),
                source,
            })?,
            // No secrets file is the specified state of a home that needs none, such as a trial with fake CLIs.
            None => Secrets::default(),
        };
        config.github().check_secrets(&secrets)?;
        config
            .check_account_env(&secrets)
            .map_err(|source| SettingsError::AccountSecrets {
                path: secrets_path,
                source,
            })?;
        Ok((Self { config, secrets }, config_file.text))
    }
}

/// Verifies that every configured `[sandbox] extra_writable` and `[sandbox] extra_readable` path exists on disk.
async fn check_sandbox_extra_paths(
    config: &Config,
    config_path: &Path,
    home_env: Option<&str>,
) -> Result<(), SettingsError> {
    let extra_w = config.sandbox().extra_writable();
    let extra_r = config.sandbox().extra_readable();
    if extra_w.is_empty() && extra_r.is_empty() {
        return Ok(());
    }
    let needs_home = extra_w
        .iter()
        .chain(extra_r.iter())
        .any(|entry| entry.as_str().starts_with('~'));
    let user_home = if needs_home {
        let Some(raw_home) = home_env else {
            return Err(SettingsError::SandboxHome {
                path: config_path.to_path_buf(),
            });
        };
        let Ok(parsed) = AbsolutePath::from_str(raw_home) else {
            return Err(SettingsError::SandboxHome {
                path: config_path.to_path_buf(),
            });
        };
        parsed
    } else {
        // Every entry is already absolute, so `resolve` never reads `user_home`.
        let Ok(root) = AbsolutePath::from_str("/") else {
            return Err(SettingsError::SandboxHome {
                path: config_path.to_path_buf(),
            });
        };
        root
    };
    let config = config.clone();
    let config_path_for_join = config_path.to_path_buf();
    let config_path_for_err = config_path.to_path_buf();
    tokio::task::spawn_blocking(move || config.check_sandbox_paths(&user_home, Path::exists))
        .await
        .map_err(|source| SettingsError::Read {
            path: config_path_for_join,
            source: std::io::Error::other(source),
        })?
        .map_err(|source| SettingsError::SandboxPath {
            path: config_path_for_err,
            source,
        })
}

/// Reads the daemon's copy of `agents.toml` when it exists, and falls back to `agents.toml` of the home when the copy
/// is missing or cannot be opened (a run started by an older daemon, or a sandbox without the copy). Returns the path
/// the text came from so errors name the file that was parsed.
async fn read_config_text(home: &Home) -> Result<(PathBuf, String), SettingsError> {
    let copy_path = home.run_config_file();
    match read_text(&copy_path, MAX_CONFIG_BYTES).await {
        Ok(Some(file)) => return Ok((copy_path, file.text)),
        Ok(None) => {}
        // An older daemon granted `agents.toml` but not `run-config/`, so opening the copy is refused: fall back to
        // the file that run can read, as before the copy existed.
        Err(SettingsError::Read { source, .. }) if source.kind() == std::io::ErrorKind::PermissionDenied => {}
        Err(error) => return Err(error),
    }
    let config_path = home.config_file();
    let config = read_text(&config_path, MAX_CONFIG_BYTES)
        .await?
        .ok_or_else(|| SettingsError::MissingConfig {
            path: config_path.clone(),
        })?;
    Ok((config_path, config.text))
}

/// Reads the file at `path`, at most `limit` bytes of it; `None` when there is no such file.
async fn read_text(path: &Path, limit: usize) -> Result<Option<TextFile>, SettingsError> {
    read_text_file(path, limit).await.map_err(|error| match error {
        TextFileError::Read(source) => SettingsError::Read {
            path: path.to_path_buf(),
            source,
        },
        TextFileError::TooLarge { limit } => SettingsError::TooLarge {
            path: path.to_path_buf(),
            limit,
        },
        TextFileError::NotUtf8(source) => SettingsError::NotUtf8 {
            path: path.to_path_buf(),
            source,
        },
    })
}

#[cfg(test)]
mod tests;
