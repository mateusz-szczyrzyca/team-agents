//! Pure parser: extracts item IDs from the `## What and why` section of a PR description.

use crate::ids::ItemId;

/// Parses item IDs from lines starting with `- Item <id>:` inside the `## What and why` section of a PR description.
///
/// Only IDs that appear in `valid_ids` are returned — any ID not in the team's items is ignored.
/// Lines without the `- Item ` prefix, or lines outside the `## What and why` section, are skipped.
///
/// The `## What and why` section ends at the next heading of the same or higher level (i.e., `##` or `#`).
/// Deeper sub-headings (e.g. `###`) do not end the section.
#[must_use]
pub fn items_named_in_description(text: &str, valid_ids: &[ItemId]) -> Vec<ItemId> {
    let mut found = Vec::new();
    let mut in_section = false;
    let mut section_level: Option<usize> = None;

    for line in text.lines() {
        let trimmed = line.trim_start();
        // Detect headings: lines starting with 1-6 `#` followed by a space.
        let heading_level = trimmed
            .chars()
            .take_while(|c| *c == '#')
            .count();
        if heading_level > 0
            && heading_level <= 6
            && trimmed.as_bytes().get(heading_level) == Some(&b' ')
        {
            let title = trimmed[heading_level..].trim().trim_end_matches('#').trim();
            if in_section {
                // A new heading at the same or higher level ends the section.
                if let Some(level) = section_level {
                    if heading_level <= level {
                        in_section = false;
                        section_level = None;
                    }
                }
            }
            if title.eq_ignore_ascii_case("What and why") {
                in_section = true;
                section_level = Some(heading_level);
            }
            continue;
        }

        if !in_section {
            continue;
        }

        // Look for lines starting with "- Item <id>:"
        if let Some(rest) = trimmed.strip_prefix("- Item ") {
            if let Some(end) = rest.find(':') {
                let raw_id = rest[..end].trim();
                if let Ok(item_id) = raw_id.parse::<ItemId>() {
                    if valid_ids.contains(&item_id) {
                        found.push(item_id);
                    }
                }
            }
        }
    }

    found
}

#[cfg(test)]
mod tests;