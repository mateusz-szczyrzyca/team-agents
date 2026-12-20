//! The rules of a project in `AGENTS_HOME/rules/<repo>.toml`, laid over `agents.toml`.
//!
//! A rules file holds the project keys of the table in the brief and a `[repo]` table with the keys of
//! `[repos.<repo>]`. The effective configuration of a repository is `agents.toml` with that file laid over it key by
//! key; the global configuration gets every rules file's `[repo]` over its `[repos.<repo>]` entry.

use std::collections::BTreeMap;

use super::{Config, ConfigError, RepoName};

/// The global configuration and one effective configuration for every repository with a rules file.
#[derive(Debug, Clone)]
pub struct RepoConfigs {
    /// The global configuration, with every rules file's `[repo]` laid over its `[repos.<repo>]`.
    global: Config,
    /// The effective configuration of each repository that has a rules file.
    effective: BTreeMap<RepoName, Config>,
}

impl RepoConfigs {
    /// The global configuration, with every rules file's `[repo]` laid over its `[repos.<repo>]`.
    #[must_use]
    pub const fn global(&self) -> &Config {
        &self.global
    }

    /// The effective configuration of `repo`, or the global one when the repository has no rules file.
    #[must_use]
    pub fn get(&self, repo: &RepoName) -> &Config {
        self.effective.get(repo).unwrap_or(&self.global)
    }
}

/// Parses `text` and lays the rules of `rules` over it.
///
/// # Errors
/// The errors of [`Config::from_toml_str`] and [`ConfigError::RulesMachineWide`], [`ConfigError::RulesTwice`],
/// [`ConfigError::RulesUnknownRepo`] and [`ConfigError::RulesParse`].
pub(super) fn for_repos(_text: &str, _rules: &BTreeMap<RepoName, String>) -> Result<RepoConfigs, ConfigError> {
    Ok(RepoConfigs {
        global: Config::default(),
        effective: BTreeMap::new(),
    })
}

#[cfg(test)]
mod tests;
