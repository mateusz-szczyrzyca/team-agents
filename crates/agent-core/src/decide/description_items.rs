//! Pure parser: extracts item IDs from the `## What and why` section of a PR description.

use crate::ids::ItemId;

/// Heading level (`##`) of the `What and why` section.
const SECTION_LEVEL: usize = 2;

/// Parses item IDs from lines starting with `- Item <id>:` inside the `## What and why` section of a PR description.
///
/// Only IDs that appear in `valid_ids` are returned — any ID not in the team's items is ignored.
/// Lines without the `- Item ` prefix, or lines outside the `## What and why` section, are skipped.
///
/// Only a heading of level two named `What and why` opens the section; it ends at the next heading of level two or
/// above. Deeper sub-headings (e.g. `###`) do not end it, and do not open it when they sit under another section.
#[must_use]
pub fn items_named_in_description(text: &str, valid_ids: &[ItemId]) -> Vec<ItemId> {
    let mut found = Vec::new();
    // Whether the lines being read are inside the `## What and why` section.
    let mut in_section = false;

    for line in text.lines() {
        let trimmed = line.trim_start();
        // Detect headings: lines starting with 1-6 `#` followed by a space.
        let heading_level = trimmed.chars().take_while(|c| *c == '#').count();
        if heading_level > 0 && heading_level <= 6 && trimmed.as_bytes().get(heading_level) == Some(&b' ') {
            if let Some(rest) = trimmed.get(heading_level..) {
                let title = rest.trim().trim_end_matches('#').trim();
                if heading_level <= SECTION_LEVEL {
                    in_section = heading_level == SECTION_LEVEL && title.eq_ignore_ascii_case("What and why");
                }
            }
            continue;
        }

        if !in_section {
            continue;
        }

        // Look for lines starting with "- Item <id>:"
        if let Some(rest) = trimmed.strip_prefix("- Item ")
            && let Some(end) = rest.find(':')
            && let Some(raw_id) = rest.get(..end)
            && let Ok(item_id) = raw_id.trim().parse::<ItemId>()
            && valid_ids.contains(&item_id)
        {
            found.push(item_id);
        }
    }

    found
}

#[cfg(test)]
mod tests;
