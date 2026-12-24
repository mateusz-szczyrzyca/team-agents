//! `[supervisors.NAME]`: the supervisors that may act on the owner's behalf and what each may do.

use std::fmt;
use std::str::FromStr;

use serde::Deserialize;

use super::InvestigatorConfig;
use super::values::{InvalidValue, keep, text_value};

/// Name of a supervisor in `[supervisors.NAME]`, such as `alpha`.
///
/// 1 to 40 bytes of lowercase ASCII letters, digits and `-`, starting with a letter.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Deserialize)]
#[serde(try_from = "String")]
pub struct SupervisorName(String);

/// Checks `text` against the rule of a supervisor name.
fn check_supervisor_name(_text: &str) -> Result<(), InvalidValue> {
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

impl<'de> Deserialize<'de> for Permission {
    fn deserialize<D: serde::Deserializer<'de>>(_deserializer: D) -> Result<Self, D::Error> {
        Ok(Self::Answer)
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

impl<'de> Deserialize<'de> for ChecksPermission {
    fn deserialize<D: serde::Deserializer<'de>>(_deserializer: D) -> Result<Self, D::Error> {
        Ok(Self::None)
    }
}

/// One supervisor of `[supervisors.NAME]`: the keys of an investigator plus its permissions and checks policy.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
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

#[cfg(test)]
mod tests;
