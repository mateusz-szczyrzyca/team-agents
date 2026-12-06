//! Parses the release notes a per-item pull request leaves for the merge harness.

use std::collections::BTreeSet;

/// A permitted release-note section, in the order used in `WhatsNew`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Heading {
    /// A capability the user can now use.
    NewFeatures,
    /// An incorrect behavior that was corrected.
    BugFixes,
    /// An improvement to an existing capability.
    Enhancements,
    /// Settings the user may need to update.
    Configuration,
}

impl Heading {
    /// The heading without its Markdown prefix.
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::NewFeatures => "New features",
            Self::BugFixes => "Bug fixes",
            Self::Enhancements => "Enhancements",
            Self::Configuration => "Configuration",
        }
    }
}

/// One release-note bullet with validated tags in configured order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FragmentLine {
    /// The crates or modules the line describes.
    pub tags: Vec<String>,
    /// The bullet's text after its tags.
    pub text: String,
}

/// Validated release notes, grouped in the standard section order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fragment {
    /// Only sections present in the source, sorted by heading.
    sections: Vec<(Heading, Vec<FragmentLine>)>,
}

impl Fragment {
    /// The parsed sections in `WhatsNew` heading order.
    #[must_use]
    pub fn sections(&self) -> &[(Heading, Vec<FragmentLine>)] {
        &self.sections
    }

    /// The union of the tags on every release-note line.
    #[must_use]
    pub fn tags(&self) -> BTreeSet<String> {
        self.sections
            .iter()
            .flat_map(|(_, lines)| lines)
            .flat_map(|line| line.tags.iter().cloned())
            .collect()
    }
}

/// Why a release-note fragment cannot be used; lines are one-based.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FragmentError {
    /// A grammar violation at a one-based line in the fragment.
    #[error("invalid release fragment at line {line}: {reason}")]
    Invalid {
        /// The first line that breaks the fragment grammar.
        line: usize,
        /// What to correct on that line.
        reason: FragmentReason,
    },
}

/// A grammar violation in a release-note fragment.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FragmentReason {
    /// A heading outside the four supported sections.
    #[error("use one of the four release headings")]
    UnknownHeading,
    /// The same section appeared twice.
    #[error("each release heading may appear only once")]
    DuplicateHeading,
    /// Text appeared before any section.
    #[error("put a release heading before the first bullet")]
    BeforeHeading,
    /// A bullet has no tag or no text.
    #[error("write a bullet with tags and nonempty text")]
    InvalidBullet,
    /// A tag is absent from the repository's configured list.
    #[error("unknown release tag {tag}")]
    UnknownTag {
        /// The unrecognized tag.
        tag: String,
    },
    /// Tags repeat or are not in the configured order.
    #[error("write each tag once, in configured order")]
    TagOrder,
}

/// Parses release headings and tagged bullets using the repository's ordered list of known tags.
///
/// # Errors
/// Returns [`FragmentError`] for the first malformed heading or bullet, with its one-based line.
pub fn parse_fragment(text: &str, tags: &[String]) -> Result<Fragment, FragmentError> {
    let mut sections: Vec<(Heading, Vec<FragmentLine>)> = Vec::new();
    for (offset, raw) in text.lines().enumerate() {
        let line = offset.saturating_add(1);
        let raw = raw.trim();
        if raw.is_empty() {
            continue;
        }
        let fail = |reason| FragmentError::Invalid { line, reason };
        if raw.starts_with('#') {
            let heading = match raw {
                "### New features" => Heading::NewFeatures,
                "### Bug fixes" => Heading::BugFixes,
                "### Enhancements" => Heading::Enhancements,
                "### Configuration" => Heading::Configuration,
                _ => return Err(fail(FragmentReason::UnknownHeading)),
            };
            if sections.iter().any(|(found, _)| *found == heading) {
                return Err(fail(FragmentReason::DuplicateHeading));
            }
            sections.push((heading, Vec::new()));
        } else {
            let Some((_, lines)) = sections.last_mut() else {
                return Err(fail(FragmentReason::BeforeHeading));
            };
            lines.push(parse_line(raw, tags).map_err(fail)?);
        }
    }
    sections.sort_by_key(|(heading, _)| *heading);
    Ok(Fragment { sections })
}

/// Parses the tag prefix and keeps the remaining bullet text verbatim.
fn parse_line(raw: &str, known: &[String]) -> Result<FragmentLine, FragmentReason> {
    let mut rest = raw.strip_prefix("- ").ok_or(FragmentReason::InvalidBullet)?;
    let mut tags = Vec::new();
    let mut previous = None;
    while let Some(after_open) = rest.strip_prefix('[') {
        let (tag, after_close) = after_open.split_once(']').ok_or(FragmentReason::InvalidBullet)?;
        let rank = known
            .iter()
            .position(|known| known == tag)
            .ok_or_else(|| FragmentReason::UnknownTag { tag: tag.to_owned() })?;
        if previous.is_some_and(|previous| previous >= rank) {
            return Err(FragmentReason::TagOrder);
        }
        tags.push(tag.to_owned());
        previous = Some(rank);
        rest = after_close
            .strip_prefix(' ')
            .ok_or(FragmentReason::InvalidBullet)?
            .trim_start();
    }
    if tags.is_empty() || rest.is_empty() {
        return Err(FragmentReason::InvalidBullet);
    }
    Ok(FragmentLine {
        tags,
        text: rest.to_owned(),
    })
}

#[cfg(test)]
mod tests;
