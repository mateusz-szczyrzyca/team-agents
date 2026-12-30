//! The settings of a home: `agents.toml` and `secrets.toml`, read from disk.
//!
//! The core parses and checks the text ([`Config::from_toml_str`], [`Secrets::parse`]); reading the files, with a bound
//! on their size and the mode of the secrets file, is the runtime's job.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use agent_core::config::{
    AbsolutePath, AccountSecretsError, Config, ConfigError, InvalidValue, MAX_CONFIG_BYTES, MAX_SECRETS_BYTES,
    RepoConfigs, RepoName, Resources, SandboxPathError, Secrets, SecretsError,
};

use crate::store::Home;
use crate::text_file::{TextFile, TextFileError, read_text_file};

/// The configuration and the secrets of one home.
#[derive(Debug, Clone)]
pub struct Settings {
    /// The global configuration, with every rules file's `[repo]` laid over its `[repos.<repo>]` entry and the
    /// effective configuration of each repository with a rules file attached.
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
    /// `agents.toml` or a repository rules file is not a valid configuration.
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
        /// Why the name is not a repository name.
        #[source]
        source: InvalidValue,
    },
    /// A rules file name is not UTF-8 text.
    #[error("{path:?} is not named with UTF-8 text: expected <repo>.toml")]
    InvalidRulesFileName {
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
    pub fn config_for(&self, repo: &RepoName) -> &Config {
        self.config.repository_config(repo).unwrap_or(&self.config)
    }

    /// Reads and parses only the configuration of `home`: the daemon's copy `run-config/agents.toml` when it can be
    /// read, and `agents.toml` of `home` when the copy is missing or cannot be opened (`NotFound` or
    /// `PermissionDenied`, as in a run started by an older daemon). Other errors from the copy are returned, not
    /// hidden by the fallback. Rules come from `run-config/rules/` when it can be read, and from `rules/` of the home
    /// otherwise. Neither opens `secrets.toml` nor checks `[sandbox]` extra paths.
    ///
    /// Used by in-run commands (`guard-commit`, `_delegation-check`, `_board_done_check`) that run inside a `full`
    /// sandbox where `secrets.toml` is unreadable.
    ///
    /// # Errors
    /// [`SettingsError::MissingConfig`], [`SettingsError::Read`], [`SettingsError::NotUtf8`], [`SettingsError::TooLarge`],
    /// [`SettingsError::InvalidRulesFile`], or [`SettingsError::Config`].
    pub async fn load_config(home: &Home) -> Result<Config, SettingsError> {
        let configs = read_in_run_configs(home).await?;
        Ok(configs.into_config_with_effective())
    }

    /// Reads the configuration of `home` for `repo`, with its rules file laid over `agents.toml`.
    ///
    /// # Errors
    /// The same [`SettingsError`] variants as [`Settings::load_config`].
    pub async fn load_config_for(home: &Home, repo: &RepoName) -> Result<Config, SettingsError> {
        let configs = read_in_run_configs(home).await?;
        Ok(configs.get(repo).clone())
    }

    /// Reads `agents.toml` and every rules file of `home`, and returns the effective configuration of `repo`: its
    /// rules file laid over `agents.toml`, or the global configuration when the repository has no rules file. `None`
    /// when `agents.toml` does not exist, so that a client-only home without a configuration can still start a run.
    ///
    /// # Errors
    /// [`SettingsError::Read`], [`SettingsError::NotUtf8`], [`SettingsError::TooLarge`],
    /// [`SettingsError::InvalidRulesFileName`] or [`SettingsError::Config`] when a file cannot be read or is refused.
    pub async fn load_home_config_for(home: &Home, repo: &RepoName) -> Result<Option<Config>, SettingsError> {
        let config_path = home.config_file();
        let Some(file) = read_text(&config_path, MAX_CONFIG_BYTES).await? else {
            return Ok(None);
        };
        let rules = read_rules_dir(&home.rules_dir()).await?.unwrap_or_default();
        parse_home_configs(home, &file.text, &rules).map(|configs| Some(configs.get(repo).clone()))
    }

    /// Reads `agents.toml` and the rules files of `home` synchronously; `None` when `agents.toml` does not exist. Used
    /// by callers outside the async runtime (`agent status`), with the same strict parsing as
    /// [`Settings::load_config`] but from the home itself.
    ///
    /// # Errors
    /// The same [`SettingsError`] variants as [`Settings::load_config`].
    pub fn load_home_config_sync(home: &Home) -> Result<Option<Config>, SettingsError> {
        let config_path = home.config_file();
        let Some(text) = read_text_sync(&config_path, MAX_CONFIG_BYTES)? else {
            return Ok(None);
        };
        let rules = read_rules_dir_sync(&home.rules_dir())?.unwrap_or_default();
        parse_home_configs(home, &text, &rules).map(|configs| Some(configs.global().clone()))
    }

    /// Reads `agents.toml`, its rules files and `secrets.toml` of `home`.
    ///
    /// # Errors
    /// [`SettingsError`]: a missing configuration, a file that cannot be read, is not UTF-8 or is too long, a
    /// configuration, a rules file or a secrets file that its parser refuses (a secrets file that others can read
    /// among them), missing or unresolvable `[sandbox]` extra paths (or unset/non-absolute `HOME` when expanding
    /// `~`), and secrets of accounts that do not fit the configuration's accounts.
    pub async fn load(home: &Home) -> Result<Self, SettingsError> {
        let (settings, _) = Self::load_with_config_text(home).await?;
        Ok(settings)
    }

    /// Reads `agents.toml`, its rules files and `secrets.toml` of `home`, and returns the exact text of `agents.toml`
    /// that was parsed alongside the settings, so the daemon can copy it for its runs without reading the file again.
    ///
    /// # Errors
    /// The same [`SettingsError`] variants as [`Settings::load`].
    pub async fn load_with_config_text(home: &Home) -> Result<(Self, String), SettingsError> {
        let (settings, config_text, _, _) = Self::load_with_config_and_rules_text(home).await?;
        Ok((settings, config_text))
    }

    /// Reads `agents.toml`, its rules files and `secrets.toml` of `home`, and returns the settings with the exact
    /// texts of `agents.toml` and the rules files that were parsed, so the daemon can copy them for its runs, and the
    /// `[resources.NAME]` of the rules files, which are not part of [`Settings`].
    ///
    /// # Errors
    /// The same [`SettingsError`] variants as [`Settings::load`].
    pub async fn load_with_config_and_rules_text(
        home: &Home,
    ) -> Result<(Self, String, BTreeMap<RepoName, String>, Resources), SettingsError> {
        let config_path = home.config_file();
        let config_file =
            read_text(&config_path, MAX_CONFIG_BYTES)
                .await?
                .ok_or_else(|| SettingsError::MissingConfig {
                    path: config_path.clone(),
                })?;
        let rules_dir = home.rules_dir();
        let rules = read_rules_dir(&rules_dir).await?.unwrap_or_default();
        let config = Config::for_repos(&config_file.text, &rules)
            .map_err(|source| SettingsError::Config {
                path: config_error_path(&config_path, &rules_dir, &source),
                source,
            })?
            .into_config_with_effective();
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
        config
            .check_stage_tokens(&secrets)
            .map_err(|source| SettingsError::Config {
                path: config_error_path(&config_path, &rules_dir, &source),
                source,
            })?;
        // Read again here, after the last await: a value held across the awaits above enlarges the future of every
        // caller, and the rules are already parsed once, so this cannot fail where the first parse succeeded.
        let resources = Config::for_repos(&config_file.text, &rules)
            .map_err(|source| SettingsError::Config {
                path: config_error_path(&config_path, &rules_dir, &source),
                source,
            })?
            .resources()
            .clone();
        Ok((Self { config, secrets }, config_file.text, rules, resources))
    }
}

/// Reads the in-run configuration of `home` with the rules of `run-config/rules/` or, without that copy, of `rules/`.
async fn read_in_run_configs(home: &Home) -> Result<RepoConfigs, SettingsError> {
    let (config_path, text) = read_config_text(home).await?;
    let (rules, rules_dir) = read_run_rules(home).await?;
    Config::for_repos(&text, &rules).map_err(|source| SettingsError::Config {
        path: config_error_path(&config_path, &rules_dir, &source),
        source,
    })
}

/// Parses the `agents.toml` text of `home` with the rules files that name its repositories. Both home-level loaders
/// use this one parser, so a value the daemon refuses is refused by every reader of the home.
///
/// # Errors
/// [`SettingsError::Config`] when the parser refuses the configuration or a rules file, naming that file.
fn parse_home_configs(
    home: &Home,
    config_text: &str,
    rules: &BTreeMap<RepoName, String>,
) -> Result<RepoConfigs, SettingsError> {
    let config_path = home.config_file();
    let rules_dir = home.rules_dir();
    Config::for_repos(config_text, rules).map_err(|source| SettingsError::Config {
        path: config_error_path(&config_path, &rules_dir, &source),
        source,
    })
}

/// The file a configuration refusal is attributed to: the rules file for a rules refusal, `agents.toml` otherwise.
fn config_error_path(config_path: &Path, rules_dir: &Path, error: &ConfigError) -> PathBuf {
    error.rules_repo().map_or_else(
        || config_path.to_path_buf(),
        |repo| rules_dir.join(format!("{repo}.toml")),
    )
}

/// Reads the rules files of `run-config/rules/`, falling back to `rules/` of the home when the copy is absent or
/// cannot be opened (a run started by an older daemon, or a sandbox without the copy). Returns the directory used so
/// errors name the files that were read.
async fn read_run_rules(home: &Home) -> Result<(BTreeMap<RepoName, String>, PathBuf), SettingsError> {
    let copy_dir = home.run_config_rules_dir();
    match read_rules_dir(&copy_dir).await {
        Ok(Some(rules)) => return Ok((rules, copy_dir)),
        Ok(None) => {}
        Err(SettingsError::Read { path, source })
            if path == copy_dir && source.kind() == std::io::ErrorKind::PermissionDenied => {}
        Err(error) => return Err(error),
    }
    let home_dir = home.rules_dir();
    let rules = read_rules_dir(&home_dir).await?.unwrap_or_default();
    Ok((rules, home_dir))
}

/// Reads every `.toml` file of `directory` as the rules file of the repository named by its stem; `None` when the
/// directory does not exist. A non-`.toml` entry is ignored and logged.
async fn read_rules_dir(directory: &Path) -> Result<Option<BTreeMap<RepoName, String>>, SettingsError> {
    let Some(paths) = list_rules_files(directory)
        .await
        .map_err(|source| SettingsError::Read {
            path: directory.to_path_buf(),
            source,
        })?
    else {
        return Ok(None);
    };
    let mut rules = BTreeMap::new();
    for path in paths {
        let repo = repo_name_from_rules_path(&path)?;
        // A file that vanished between listing and reading has no rule to load.
        if let Some(file) = read_text(&path, MAX_CONFIG_BYTES).await? {
            rules.insert(repo, file.text);
        }
    }
    Ok(Some(rules))
}

/// The repository named by a rules file path, or why the file stem is not a repository name.
fn repo_name_from_rules_path(path: &Path) -> Result<RepoName, SettingsError> {
    let Some(stem) = path.file_stem().and_then(OsStr::to_str) else {
        return Err(SettingsError::InvalidRulesFileName {
            path: path.to_path_buf(),
        });
    };
    stem.parse::<RepoName>()
        .map_err(|source| SettingsError::InvalidRulesFile {
            path: path.to_path_buf(),
            source,
        })
}

/// Lists the `.toml` files of `directory`, sorted by path; `None` when the directory does not exist. A non-`.toml`
/// entry is ignored and logged with [`agent_core::log::LogEvent::RulesEntryIgnored`].
///
/// # Errors
/// The I/O failure of reading the directory or its entries.
pub(crate) async fn list_rules_files(directory: &Path) -> std::io::Result<Option<Vec<PathBuf>>> {
    let mut entries = match tokio::fs::read_dir(directory).await {
        Ok(entries) => entries,
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => return Err(source),
    };
    let mut paths = Vec::new();
    while let Some(entry) = entries.next_entry().await? {
        let path = entry.path();
        if entry.file_type().await?.is_dir() {
            // `rules/<repo>/` holds the named rules texts of a repository; it is not a rules file.
            continue;
        }
        if path.extension() == Some(OsStr::new("toml")) {
            paths.push(path);
        } else {
            tracing::warn!(
                event = agent_core::log::LogEvent::RulesEntryIgnored.as_str(),
                path = %path.display(),
                "ignoring a rules entry that is not a .toml file"
            );
        }
    }
    paths.sort();
    Ok(Some(paths))
}

/// Lists the `.toml` files of `directory` synchronously, sorted by path; `None` when the directory does not exist.
fn list_rules_files_sync(directory: &Path) -> std::io::Result<Option<Vec<PathBuf>>> {
    let entries = match std::fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => return Err(source),
    };
    let mut paths = Vec::new();
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            // `rules/<repo>/` holds the named rules texts of a repository; it is not a rules file.
            continue;
        }
        if path.extension() == Some(OsStr::new("toml")) {
            paths.push(path);
        } else {
            tracing::warn!(
                event = agent_core::log::LogEvent::RulesEntryIgnored.as_str(),
                path = %path.display(),
                "ignoring a rules entry that is not a .toml file"
            );
        }
    }
    paths.sort();
    Ok(Some(paths))
}

/// Reads every `.toml` file of `directory` as the rules file of the repository named by its stem synchronously.
fn read_rules_dir_sync(directory: &Path) -> Result<Option<BTreeMap<RepoName, String>>, SettingsError> {
    let Some(paths) = list_rules_files_sync(directory).map_err(|source| SettingsError::Read {
        path: directory.to_path_buf(),
        source,
    })?
    else {
        return Ok(None);
    };
    let mut rules = BTreeMap::new();
    for path in paths {
        let repo = repo_name_from_rules_path(&path)?;
        let Some(text) = read_text_sync(&path, MAX_CONFIG_BYTES)? else {
            continue;
        };
        rules.insert(repo, text);
    }
    Ok(Some(rules))
}

/// Reads the text file at `path` synchronously with the same size bound and regular-file check as [`read_text_file`].
fn read_text_sync(path: &Path, limit: usize) -> Result<Option<String>, SettingsError> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;

    let file = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(rustix::fs::OFlags::NONBLOCK.bits().cast_signed())
        .open(path)
    {
        Ok(file) => file,
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(SettingsError::Read {
                path: path.to_path_buf(),
                source,
            });
        }
    };
    let metadata = file.metadata().map_err(|source| SettingsError::Read {
        path: path.to_path_buf(),
        source,
    })?;
    if !metadata.file_type().is_file() {
        return Err(SettingsError::Read {
            path: path.to_path_buf(),
            source: std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "not a regular file: a FIFO, a socket or a device is refused",
            ),
        });
    }
    let bound = u64::try_from(limit).map_or(u64::MAX, |limit| limit.saturating_add(1));
    let mut bytes = Vec::new();
    file.take(bound)
        .read_to_end(&mut bytes)
        .map_err(|source| SettingsError::Read {
            path: path.to_path_buf(),
            source,
        })?;
    if bytes.len() > limit {
        return Err(SettingsError::TooLarge {
            path: path.to_path_buf(),
            limit,
        });
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|source| SettingsError::NotUtf8 {
            path: path.to_path_buf(),
            source,
        })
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
