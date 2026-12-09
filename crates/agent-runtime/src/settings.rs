//! The settings of a home: `agents.toml` and `secrets.toml`, read from disk.
//!
//! The core parses and checks the text ([`Config::from_toml_str`], [`Secrets::parse`]); reading the files, with a bound
//! on their size and the mode of the secrets file, is the runtime's job.

use std::path::{Path, PathBuf};
use std::str::FromStr;

use agent_core::config::{
    AbsolutePath, AccountSecretsError, Config, ConfigError, MAX_CONFIG_BYTES, MAX_SECRETS_BYTES, SandboxPathError,
    Secrets, SecretsError,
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
    /// Reads `agents.toml` and `secrets.toml` of `home`.
    ///
    /// # Errors
    /// [`SettingsError`]: a missing configuration, a file that cannot be read, is not UTF-8 or is too long, a
    /// configuration or a secrets file that its parser refuses (a secrets file that others can read among them),
    /// missing or unresolvable `[sandbox]` extra paths (or unset/non-absolute `HOME` when expanding `~`), and
    /// secrets of accounts that do not fit the configuration's accounts.
    pub async fn load(home: &Home) -> Result<Self, SettingsError> {
        let config_path = home.config_file();
        let config = read_text(&config_path, MAX_CONFIG_BYTES)
            .await?
            .ok_or_else(|| SettingsError::MissingConfig {
                path: config_path.clone(),
            })?;
        let config = Config::from_toml_str(&config.text).map_err(|source| SettingsError::Config {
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
        config
            .check_account_env(&secrets)
            .map_err(|source| SettingsError::AccountSecrets {
                path: secrets_path,
                source,
            })?;
        Ok(Self { config, secrets })
    }
}

/// Verifies that every configured `[sandbox] extra_writable` and `[sandbox] extra_readable` path exists on disk.
async fn check_sandbox_extra_paths(
    config: &Config,
    config_path: &Path,
    home_env: Option<&str>,
) -> Result<(), SettingsError> {
    if config.sandbox().extra_writable().is_empty() && config.sandbox().extra_readable().is_empty() {
        return Ok(());
    }
    let Some(raw_home) = home_env else {
        return Err(SettingsError::SandboxHome {
            path: config_path.to_path_buf(),
        });
    };
    let Ok(user_home) = AbsolutePath::from_str(raw_home) else {
        return Err(SettingsError::SandboxHome {
            path: config_path.to_path_buf(),
        });
    };
    config
        .check_sandbox_paths(&user_home, Path::exists)
        .map_err(|source| SettingsError::SandboxPath {
            path: config_path.to_path_buf(),
            source,
        })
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
