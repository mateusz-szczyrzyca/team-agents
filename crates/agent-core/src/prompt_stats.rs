//! The size of the prompts of the runs, per section and per day: the numbers of the `/stats` page.
//!
//! A prompt is measured in Unicode scalar values (what SQLite's `length()` counts for text) and in estimated
//! tokens. The functions here do no I/O: the caller reads the prompts and passes them in.

use std::collections::BTreeMap;

use crate::kinds::{CliKind, Role};

/// The characters of a prompt per token, used to estimate the tokens of a text the CLI did not count.
///
/// An estimate only: measured on 03.12.2026 on the prompts of the runs, one token was about 4.3 characters.
pub const CHARS_PER_TOKEN: u64 = 4;

/// Estimates the tokens of a text of `chars` characters: the characters divided by [`CHARS_PER_TOKEN`], rounded up.
#[must_use]
pub fn estimated_tokens(_chars: u64) -> u64 {
    0
}

/// The name of a section of a prompt: the heading text without its `#` marks, cut before the first ` (` and before
/// the first `: `, trimmed. Never empty: a heading with nothing left is named `(untitled)`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SectionName(String);

impl SectionName {
    /// The name as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// One section of a prompt: its name and the characters of its heading line and of every line under it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    /// The name of the section; a name that occurs twice in a prompt is one section.
    pub name: SectionName,
    /// Characters of the section (Unicode scalar values), its heading included.
    pub chars: u64,
}

/// Splits a prompt into its sections, in the order of their first appearance.
///
/// A section starts at a line beginning with `# ` or `## ` outside a fenced block. Text before the first heading is
/// the section `(before the first heading)`. The characters of all sections add up to the characters of the prompt.
#[must_use]
pub fn sections(_prompt: &str) -> Vec<Section> {
    Vec::new()
}

/// The runs of one group (a role, a CLI kind or a section) on one day: how many, their characters, the longest.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Totals {
    /// Number of runs in the group.
    runs: u64,
    /// Sum of the characters of those runs (or of the section in them).
    chars: u64,
    /// The largest number of characters of one run (or of the section in one run).
    longest: u64,
}

impl Totals {
    /// Number of runs.
    #[must_use]
    pub const fn runs(&self) -> u64 {
        self.runs
    }

    /// Total characters.
    #[must_use]
    pub const fn chars(&self) -> u64 {
        self.chars
    }

    /// Characters of the longest run.
    #[must_use]
    pub const fn longest(&self) -> u64 {
        self.longest
    }
}

/// The prompt statistics of the runs of one day, aggregated per role, per CLI kind and per section name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DayStats {
    /// Totals per role; a role without runs is absent.
    roles: BTreeMap<Role, Totals>,
    /// Totals per CLI kind; a kind without runs is absent.
    clis: BTreeMap<CliKind, Totals>,
    /// Totals per section name; a section that no run holds is absent.
    sections: BTreeMap<SectionName, Totals>,
}

impl DayStats {
    /// Adds one run with its prompt to the statistics.
    pub fn add(&mut self, _role: Role, _cli: CliKind, _prompt: &str) {}

    /// Adds the runs of `other` to these statistics; the result equals adding each run to one value.
    pub fn merge(&mut self, _other: &DayStats) {}

    /// The totals of the runs of `role`; all zero when there is none.
    #[must_use]
    pub fn role(&self, role: Role) -> Totals {
        self.roles.get(&role).copied().unwrap_or_default()
    }

    /// The totals of the runs of `cli`; all zero when there is none.
    #[must_use]
    pub fn cli(&self, cli: CliKind) -> Totals {
        self.clis.get(&cli).copied().unwrap_or_default()
    }

    /// The totals of the section named `name`; all zero when no run holds it.
    #[must_use]
    pub fn section(&self, name: &str) -> Totals {
        self.sections
            .iter()
            .find(|(found, _)| found.as_str() == name)
            .map(|(_, totals)| *totals)
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests;
