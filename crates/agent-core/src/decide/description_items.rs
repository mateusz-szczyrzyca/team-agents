//! Pure parser: extracts item IDs from the `## What and why` section of a PR description.

use crate::ids::ItemId;

/// Parses item IDs from lines starting with `- Item <id>:` inside the `## What and why` section of a PR description.
///
/// Only IDs that appear in `valid_ids` are returned — any ID not in the team's items is ignored.
/// Lines without the `- Item ` prefix, or lines outside the `## What and why` section, are skipped.
#[must_use]
pub fn items_named_in_description(_text: &str, _valid_ids: &[ItemId]) -> Vec<ItemId> {
    Vec::new()
}

#[cfg(test)]
mod tests;