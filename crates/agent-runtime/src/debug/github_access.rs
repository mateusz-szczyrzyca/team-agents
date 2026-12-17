//! Credential access facts suitable for diagnostic summaries.

use agent_core::config::{Config, Secrets};
use std::ffi::OsString;

/// Describes access and accidental sharing without including credential values.
pub(super) fn line(
    _config: &Config,
    _secrets: &Secrets,
    _inherited: impl IntoIterator<Item = (OsString, OsString)>,
) -> String {
    String::new()
}

#[cfg(test)]
mod tests;
