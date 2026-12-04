//! The size of the prompts of the runs, per section and per day: the numbers of the `/stats` page.
//!
//! A prompt is measured in Unicode scalar values (what SQLite's `length()` counts for text) and in estimated
//! tokens. The functions here do no I/O: the caller reads the prompts and passes them in.

use std::borrow::Borrow;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use crate::kinds::{CliKind, Role};

/// The characters of a prompt per token, used to estimate the tokens of a text the CLI did not count.
///
/// An estimate only: measured on 03.12.2026 on the prompts of the runs, one token was about 4.3 characters.
pub const CHARS_PER_TOKEN: u64 = 4;

/// Estimates the tokens of a text of `chars` characters: the characters divided by [`CHARS_PER_TOKEN`], rounded up.
#[must_use]
pub fn estimated_tokens(chars: u64) -> u64 {
    chars.div_ceil(CHARS_PER_TOKEN)
}

/// The name of the section of the text before the first heading of a prompt.
const BEFORE_FIRST_HEADING: &str = "(before the first heading)";

/// The name of a section whose heading has no text left after the cut.
const UNTITLED: &str = "(untitled)";

// Counting characters converts a `usize` into the `u64` of the statistics; that is lossless on every target because
// no `usize` is wider than 64 bits.
const _: () = assert!(usize::BITS <= u64::BITS);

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

// The name's order, equality and hash are those of its text, so a map keyed by names can be searched with a `&str`.
impl Borrow<str> for SectionName {
    fn borrow(&self) -> &str {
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
pub fn sections(prompt: &str) -> Vec<Section> {
    let mut totals = SectionTotals::default();
    // The section the lines are counted into; `None` until the first line.
    let mut current: Option<Section> = None;
    let mut in_fence = false;
    for line in prompt.split_inclusive('\n') {
        // A fence line opens or closes a fenced block; a heading inside a block is text.
        let fence_line = line.starts_with("```");
        let heading = if in_fence || fence_line {
            None
        } else {
            heading_name(line)
        };
        if fence_line {
            in_fence = !in_fence;
        }
        let open = match (heading, current.take()) {
            (Some(name), finished) => {
                if let Some(finished) = finished {
                    totals.add(finished);
                }
                Section { name, chars: 0 }
            }
            (None, Some(open)) => open,
            (None, None) => Section {
                name: SectionName(BEFORE_FIRST_HEADING.to_owned()),
                chars: 0,
            },
        };
        current = Some(Section {
            chars: open.chars.saturating_add(count_chars(line)),
            ..open
        });
    }
    if let Some(finished) = current {
        totals.add(finished);
    }
    totals.into_sections()
}

/// The sections of one prompt keyed by name, so that adding a section costs the same however many came before.
#[derive(Debug, Default)]
struct SectionTotals {
    /// Each name with the place of its first appearance and its characters so far.
    by_name: HashMap<SectionName, FirstSeen>,
}

/// A section name's place among the names of a prompt and its characters.
#[derive(Debug)]
struct FirstSeen {
    /// How many distinct names appeared before this one.
    position: usize,
    /// Characters of every part of the prompt under this name.
    chars: u64,
}

impl SectionTotals {
    /// Adds the characters of `section` to its name, which takes the next place when it is new.
    fn add(&mut self, section: Section) {
        let position = self.by_name.len();
        let seen = self
            .by_name
            .entry(section.name)
            .or_insert(FirstSeen { position, chars: 0 });
        seen.chars = seen.chars.saturating_add(section.chars);
    }

    /// The sections in the order of their first appearance.
    fn into_sections(self) -> Vec<Section> {
        let mut found: Vec<(usize, Section)> = self
            .by_name
            .into_iter()
            .map(|(name, seen)| {
                (
                    seen.position,
                    Section {
                        name,
                        chars: seen.chars,
                    },
                )
            })
            .collect();
        found.sort_unstable_by_key(|(position, _)| *position);
        found.into_iter().map(|(_, section)| section).collect()
    }
}

/// The name of the section a heading line starts, or `None` when the line is not a heading (`# ` or `## `).
fn heading_name(line: &str) -> Option<SectionName> {
    let text = line.trim_end_matches(['\r', '\n']);
    if !(text.starts_with("# ") || text.starts_with("## ")) {
        return None;
    }
    Some(section_name(text))
}

/// The name of a heading: its text without the leading `#`s and spaces, cut before the first ` (` and before the
/// first `: `, trimmed.
fn section_name(heading: &str) -> SectionName {
    let text = heading.trim_start_matches(['#', ' ']);
    let text = text.split_once(" (").map_or(text, |(before, _)| before);
    let text = text.split_once(": ").map_or(text, |(before, _)| before).trim();
    if text.is_empty() {
        SectionName(UNTITLED.to_owned())
    } else {
        SectionName(text.to_owned())
    }
}

/// Adds every group of `from` to `into`, keeping the totals of a group both maps hold.
fn merge_totals<K: Ord + Clone>(into: &mut BTreeMap<K, Totals>, from: &BTreeMap<K, Totals>) {
    for (key, totals) in from {
        into.entry(key.clone()).or_default().combine(totals);
    }
}

/// The number of Unicode scalar values of `text`.
fn count_chars(text: &str) -> u64 {
    // Infallible: see the assertion above the constants of this module.
    u64::try_from(text.chars().count()).unwrap_or(u64::MAX)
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
    /// Counts one more run of `chars` characters in the group.
    fn record(&mut self, chars: u64) {
        self.runs = self.runs.saturating_add(1);
        self.chars = self.chars.saturating_add(chars);
        self.longest = self.longest.max(chars);
    }

    /// Adds the runs counted in `other` to the group: the sums add up, the longest is the larger of the two.
    fn combine(&mut self, other: &Totals) {
        self.runs = self.runs.saturating_add(other.runs);
        self.chars = self.chars.saturating_add(other.chars);
        self.longest = self.longest.max(other.longest);
    }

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
    /// The number of runs per set of section names a run holds; tells how many runs hold any of several sections.
    layouts: BTreeMap<BTreeSet<SectionName>, u64>,
}

impl DayStats {
    /// Adds one run with its prompt to the statistics.
    pub fn add(&mut self, role: Role, cli: CliKind, prompt: &str) {
        let chars = count_chars(prompt);
        self.roles.entry(role).or_default().record(chars);
        self.clis.entry(cli).or_default().record(chars);
        let mut layout = BTreeSet::new();
        for section in sections(prompt) {
            self.sections
                .entry(section.name.clone())
                .or_default()
                .record(section.chars);
            layout.insert(section.name);
        }
        let runs = self.layouts.entry(layout).or_default();
        *runs = runs.saturating_add(1);
    }

    /// Adds the runs of `other` to these statistics; the result equals adding each run to one value.
    pub fn merge(&mut self, other: &DayStats) {
        merge_totals(&mut self.roles, &other.roles);
        merge_totals(&mut self.clis, &other.clis);
        merge_totals(&mut self.sections, &other.sections);
        for (layout, runs) in &other.layouts {
            let into = self.layouts.entry(layout.clone()).or_default();
            *into = into.saturating_add(*runs);
        }
    }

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
        self.sections.get(name).copied().unwrap_or_default()
    }

    /// Every section that a run of the day holds, with its totals, in the order of the names.
    pub fn section_totals(&self) -> impl Iterator<Item = (&SectionName, Totals)> {
        self.sections.iter().map(|(name, totals)| (name, *totals))
    }

    /// The number of runs of the day that hold at least one of the sections in `names`, each run counted once.
    #[must_use]
    pub fn runs_holding_any(&self, names: &BTreeSet<SectionName>) -> u64 {
        self.layouts
            .iter()
            .filter(|(layout, _)| !layout.is_disjoint(names))
            .fold(0, |sum, (_, runs)| sum.saturating_add(*runs))
    }
}

#[cfg(test)]
mod tests;
