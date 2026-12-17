//! Credential access facts suitable for diagnostic summaries.

use agent_core::config::{AgentAccess, Config, Secrets};
use std::ffi::OsString;

/// Describes access and accidental sharing without including credential values.
pub(super) fn line(
    config: &Config,
    secrets: &Secrets,
    inherited: impl IntoIterator<Item = (OsString, OsString)>,
) -> String {
    let access = match config.github().agent_access {
        AgentAccess::Inherit => "inherit",
        AgentAccess::Read => "read",
        AgentAccess::None => "none",
    };
    let warning =
        if config.github().agent_access == AgentAccess::Inherit && holds_daemon_token(config, secrets, inherited) {
            "; warning: agents hold the daemon's GitHub token"
        } else {
            ""
        };
    format!("github: agents {access}{warning}")
}

/// Reports only configured credentials because this CLI cannot observe the daemon's inherited environment.
pub(super) fn configured_line(config: &Config, secrets: &Secrets) -> String {
    let mut summary = line(config, secrets, std::iter::empty());
    if config.github().agent_access == AgentAccess::Inherit {
        summary.push_str("; configured credentials only");
    }
    summary
}

/// Compares effective agent credentials after account overrides, including inherited variables.
fn holds_daemon_token(
    config: &Config,
    secrets: &Secrets,
    inherited: impl IntoIterator<Item = (OsString, OsString)>,
) -> bool {
    let Some(daemon) = secrets.github_token() else {
        return false;
    };
    let inherited: std::collections::BTreeMap<_, _> = inherited.into_iter().collect();
    let accounts = config
        .agents()
        .values()
        .map(|agent| agent.account.as_ref())
        .chain(config.investigators().values().map(|agent| agent.account.as_ref()));
    accounts.into_iter().any(|account| {
        ["GH_TOKEN", "GITHUB_TOKEN"].into_iter().any(|name| {
            let base = inherited
                .get(std::ffi::OsStr::new(name))
                .and_then(|value| value.to_str());
            let agent = secrets
                .agent_env()
                .iter()
                .find(|(key, _)| key.as_str() == name)
                .map(|(_, value)| value.expose());
            let public = account
                .and_then(|account| config.accounts().get(account))
                .and_then(|account| account.env().iter().find(|(key, _)| key.as_str() == name))
                .map(|(_, value)| value.as_str());
            let secret = account
                .and_then(|account| secrets.account_env().get(account))
                .and_then(|env| env.iter().find(|(key, _)| key.as_str() == name))
                .map(|(_, value)| value.expose());
            secret.or(public).or(agent).or(base) == Some(daemon.expose())
        })
    })
}

#[cfg(test)]
mod tests;
