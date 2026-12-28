//! Retains declaration order separately from the configuration's sorted lookup maps.

use std::collections::BTreeMap;

use serde::Deserialize;

use super::{ConfigError, SupervisorName};

/// Source locations of supervisor declarations before TOML tables are normalized.
#[derive(Deserialize)]
struct Declarations {
    /// Spanned values retain order for table, dotted-key and inline-table declarations.
    #[serde(default)]
    supervisors: BTreeMap<SupervisorName, toml::Spanned<toml::Value>>,
}

/// Reads source positions because the public supervisor map intentionally sorts by name.
pub(super) fn from_source(text: &str) -> Result<Vec<SupervisorName>, ConfigError> {
    let declarations: Declarations = toml::from_str(text).map_err(ConfigError::Parse)?;
    let mut names: Vec<_> = declarations.supervisors.into_iter().collect();
    names.sort_by_key(|(_, value)| value.span().start);
    Ok(names.into_iter().map(|(name, _)| name).collect())
}
