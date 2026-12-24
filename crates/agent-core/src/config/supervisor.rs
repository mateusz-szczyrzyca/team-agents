//! `[supervisors.NAME]`: the supervisors that may act on the owner's behalf and what each may do.

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use serde::Deserialize;

use super::values::{InvalidValue, ValueRule, keep, refuse, text_value};
use super::{AgentConfig, ConfigError, Control, InvestigatorConfig, Sandbox, SandboxMode};
use crate::ids::{AgentName, InvestigatorName};

/// Longest supervisor name, in bytes.
const MAX_SUPERVISOR_NAME_LEN: usize = 40;

/// Name of a supervisor in `[supervisors.NAME]`, such as `alpha`.
///
/// 1 to 40 bytes of lowercase ASCII letters, digits and `-`, starting with a letter.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Deserialize)]
#[serde(try_from = "String")]
pub struct SupervisorName(String);

/// Checks `text` against the rule of a supervisor name.
fn check_supervisor_name(text: &str) -> Result<(), InvalidValue> {
    const WHAT: &str = "supervisor name";
    let Some(first) = text.chars().next() else {
        return Err(refuse(WHAT, text, ValueRule::Empty));
    };
    if text.len() > MAX_SUPERVISOR_NAME_LEN {
        return Err(refuse(
            WHAT,
            text,
            ValueRule::TooLong {
                max: MAX_SUPERVISOR_NAME_LEN,
            },
        ));
    }
    if !first.is_ascii_lowercase() {
        let rule = if first.is_ascii_digit() {
            ValueRule::StartsWithDigit
        } else if first == '-' {
            ValueRule::StartsWithHyphen
        } else {
            ValueRule::ForbiddenChar(first)
        };
        return Err(refuse(WHAT, text, rule));
    }
    if let Some(bad) = text
        .chars()
        .find(|&c| !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'))
    {
        return Err(refuse(WHAT, text, ValueRule::ForbiddenChar(bad)));
    }
    Ok(())
}

text_value!(SupervisorName, check_supervisor_name, keep);

/// One command permission of a supervisor, named in `[supervisors.NAME] permissions`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Permission {
    /// Answer questions of the human.
    Answer,
    /// Stop a task.
    Stop,
    /// Pause a task.
    Pause,
    /// Unpause a task.
    Unpause,
    /// Resume a task.
    Resume,
    /// Renew a task.
    Renew,
    /// Send a message on the bus.
    Say,
    /// Remove a task.
    Remove,
    /// Swap an agent of a task.
    Swap,
    /// Add an agent to a task.
    Add,
    /// Accept a finding or answer.
    Accept,
    /// Start a run.
    Run,
}

impl Permission {
    /// The name of the permission as written in `[supervisors.NAME] permissions`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Answer => "answer",
            Self::Stop => "stop",
            Self::Pause => "pause",
            Self::Unpause => "unpause",
            Self::Resume => "resume",
            Self::Renew => "renew",
            Self::Say => "say",
            Self::Remove => "remove",
            Self::Swap => "swap",
            Self::Add => "add",
            Self::Accept => "accept",
            Self::Run => "run",
        }
    }
}

/// A text in `[supervisors.NAME] permissions` that names no command permission.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "unknown permission {value:?} in `permissions`: expected one of answer, stop, pause, unpause, resume, renew, say, remove, swap, add, accept, run"
)]
pub struct InvalidPermission {
    /// The refused permission name.
    pub value: String,
}

impl FromStr for Permission {
    type Err = InvalidPermission;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let permission = match text {
            "answer" => Self::Answer,
            "stop" => Self::Stop,
            "pause" => Self::Pause,
            "unpause" => Self::Unpause,
            "resume" => Self::Resume,
            "renew" => Self::Renew,
            "say" => Self::Say,
            "remove" => Self::Remove,
            "swap" => Self::Swap,
            "add" => Self::Add,
            "accept" => Self::Accept,
            "run" => Self::Run,
            _ => {
                return Err(InvalidPermission { value: text.to_owned() });
            }
        };
        Ok(permission)
    }
}

impl TryFrom<String> for Permission {
    type Error = InvalidPermission;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        text.parse()
    }
}

impl<'de> Deserialize<'de> for Permission {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

/// How much a supervisor may answer a checks question.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ChecksPermission {
    /// The supervisor may not answer checks questions.
    #[default]
    None,
    /// The supervisor may answer checks questions whose issues are all test changes.
    TestChanges,
}

impl fmt::Display for ChecksPermission {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::None => "none",
            Self::TestChanges => "test_changes",
        })
    }
}

/// A text in `[supervisors.NAME] checks` that names no checks policy.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid checks {value:?}: expected \"none\" or \"test_changes\"")]
pub struct InvalidChecksPermission {
    /// The refused checks policy.
    pub value: String,
}

impl FromStr for ChecksPermission {
    type Err = InvalidChecksPermission;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text {
            "none" => Ok(Self::None),
            "test_changes" => Ok(Self::TestChanges),
            _ => Err(InvalidChecksPermission { value: text.to_owned() }),
        }
    }
}

impl TryFrom<String> for ChecksPermission {
    type Error = InvalidChecksPermission;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        text.parse()
    }
}

impl<'de> Deserialize<'de> for ChecksPermission {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

/// One supervisor of `[supervisors.NAME]`: the keys of an investigator plus its permissions and checks policy.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SupervisorConfig {
    /// The CLI, model, arguments, account, limits and sandbox shared with `[investigators.NAME]`.
    #[serde(flatten)]
    pub investigator: InvestigatorConfig,
    /// Commands the supervisor may use; empty means read-only.
    #[serde(default)]
    pub permissions: Vec<Permission>,
    /// Whether the supervisor may answer checks questions that only change tests.
    #[serde(default)]
    pub checks: ChecksPermission,
}

/// Checks the `[supervisors.NAME]` tables against the rest of the configuration.
///
/// An empty table imposes no rule, so a configuration without `[supervisors]` reads as before.
///
/// # Errors
/// [`ConfigError::SupervisorNameIsAgent`] or [`ConfigError::SupervisorNameIsInvestigator`] for a name shared
/// with an agent or investigator; [`ConfigError::SupervisorsRequireToken`] when `[control] require_token` is not
/// `true`; [`ConfigError::SupervisorsRequireFullSandbox`] naming the key of the first weaker sandbox.
pub(super) fn check(
    supervisors: &BTreeMap<SupervisorName, SupervisorConfig>,
    agents: &BTreeMap<AgentName, AgentConfig>,
    investigators: &BTreeMap<InvestigatorName, InvestigatorConfig>,
    sandbox: &Sandbox,
    control: Control,
) -> Result<(), ConfigError> {
    if supervisors.is_empty() {
        return Ok(());
    }
    for name in supervisors.keys() {
        if agents.keys().any(|agent| agent.as_str() == name.as_str()) {
            return Err(ConfigError::SupervisorNameIsAgent { name: name.clone() });
        }
        if investigators
            .keys()
            .any(|investigator| investigator.as_str() == name.as_str())
        {
            return Err(ConfigError::SupervisorNameIsInvestigator { name: name.clone() });
        }
    }
    if !control.require_token() {
        return Err(ConfigError::SupervisorsRequireToken);
    }
    if sandbox.mode() != SandboxMode::Full {
        return Err(ConfigError::SupervisorsRequireFullSandbox {
            key: "[sandbox] mode".to_owned(),
            mode: sandbox.mode(),
        });
    }
    for (name, agent) in agents {
        if let Some(mode) = agent.sandbox
            && mode != SandboxMode::Full
        {
            return Err(ConfigError::SupervisorsRequireFullSandbox {
                key: format!("agents.{name}.sandbox"),
                mode,
            });
        }
    }
    for (name, investigator) in investigators {
        if let Some(mode) = investigator.sandbox
            && mode != SandboxMode::Full
        {
            return Err(ConfigError::SupervisorsRequireFullSandbox {
                key: format!("investigators.{name}.sandbox"),
                mode,
            });
        }
    }
    for (name, supervisor) in supervisors {
        if let Some(mode) = supervisor.investigator.sandbox
            && mode != SandboxMode::Full
        {
            return Err(ConfigError::SupervisorsRequireFullSandbox {
                key: format!("supervisors.{name}.sandbox"),
                mode,
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
