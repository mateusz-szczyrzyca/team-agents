//! The story of a round or a team: the records of the history in, the lines a person reads out.
//!
//! A story is a pure function of the records it is given ([`render`]); `--json` of `agent log` prints the same records,
//! each once ([`json_lines`]). Both choose them with [`selected`], so the text and the JSON cannot disagree about what
//! belongs to a round. Records come in the order they were written in ([`SequencedRecord::sequence`]) and are told in the
//! order of their time, a tie going to the one written first. Text alone orders uninterrupted groups of reviewer runs
//! for the same team, pull request and pass by their first recorded review requests. Missing requests leave the entire
//! group in its original order. Events retain their positions, and every run retains its timestamps and contents.

mod json;
mod text;

use std::collections::BTreeMap;
use std::io;

use serde::{Deserialize, Serialize};

use crate::cli::RunUsage;
use crate::history::{Record, SequencedRecord};
use crate::ids::{RoundId, RunId, TeamId};
use crate::local_time::Zone;

/// How many lines of a prompt a story prints unless it is asked for the whole prompt.
pub const PREVIEW_LINES: usize = 5;

/// What a story is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Selection {
    /// One round: the records linked to it, and the start of its team.
    Round(RoundId),
    /// A team: all of its records; its rounds are told one after the other.
    Team(TeamId),
}

/// How much of a prompt a story prints.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PromptView {
    /// The first [`PREVIEW_LINES`] lines and the size.
    Preview,
    /// The whole prompt, as it was stored.
    Whole,
}

/// Whether a story lists the steps of the runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepView {
    /// Every step, numbered, with its kind and time; a message is its first line, a command is cut only above a large
    /// limit.
    Listed,
    /// Every step as `Listed` does, and nothing cut: the whole message, the whole command.
    Whole,
    /// Only how many there were.
    LeftOut,
}

/// What the human text of a story shows; the JSON is always whole.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StoryOptions {
    /// How much of a prompt.
    pub prompts: PromptView,
    /// Whether the steps.
    pub steps: StepView,
}

/// The records `selection` is about, each once, in the order of their time and, for the same time, of their writing.
#[must_use]
pub fn selected<'a>(records: &'a [SequencedRecord], selection: &Selection) -> Vec<&'a SequencedRecord> {
    let mut chosen: Vec<&SequencedRecord> = match selection {
        Selection::Team(team) => records.iter().filter(|record| &record.team == team).collect(),
        Selection::Round(round) => {
            let Some(owner) = records.iter().find(|record| record.rounds.contains(round)) else {
                return Vec::new();
            };
            records
                .iter()
                .filter(|record| {
                    record.rounds.contains(round)
                        || (matches!(record.record, Record::Team(_)) && record.team == owner.team)
                })
                .collect()
        }
    };
    chosen.sort_by_key(|record| (record.at, record.sequence));
    chosen.dedup_by_key(|record| record.sequence);
    chosen
}

/// The story of `selection` as text, ending with a newline; empty when no record belongs to it. Its times are in the
/// RFC 3339 form of the files.
#[must_use]
pub fn render(records: &[SequencedRecord], selection: &Selection, options: StoryOptions) -> String {
    render_in(records, selection, options, Zone::Utc)
}

/// The story of `selection` as [`render`] writes it, with every time in `zone`: what a person reads.
#[must_use]
pub fn render_in(records: &[SequencedRecord], selection: &Selection, options: StoryOptions, zone: Zone) -> String {
    render_with_usage(records, selection, options, zone, &BTreeMap::new())
}

/// The story as [`render_in`] writes it, with the usage of each run told at its end. `usage` has the runs of the
/// history that have a row; when it is empty, as for a history written before usage was kept, no usage line is told,
/// and when it is not, a run without a row is told as not told. The story tells no exit of a run: see
/// [`render_with_facts`].
#[must_use]
pub fn render_with_usage(
    records: &[SequencedRecord],
    selection: &Selection,
    options: StoryOptions,
    zone: Zone,
    usage: &BTreeMap<RunId, RunUsage>,
) -> String {
    let facts = RunFacts {
        usage: usage.clone(),
        exits: BTreeMap::new(),
    };
    render_with_facts(records, selection, options, zone, &facts)
}

/// What the history knows of the runs of a story besides the records: told at the end of each run. Both maps hold only
/// the runs that have a row, so a history from before the rows were kept has empty maps.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RunFacts {
    /// The usage of each run that has a row; empty when the history keeps none, which tells no usage line.
    pub usage: BTreeMap<RunId, RunUsage>,
    /// How the process of each run that has a row ended; a run without one is told as before.
    pub exits: BTreeMap<RunId, RunExit>,
}

/// How the process of a run ended, as the story tells it: the code it returned or the signal that ended it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunExit {
    /// The process returned this exit code.
    Code(i32),
    /// The process was ended by this signal.
    Signal(i32),
}

/// The story as [`render_with_usage`] writes it, and with the exit of each run of `facts` that has one added to its
/// "ended:" line, unless the end already tells the exit (no `STATUS:` line).
#[must_use]
pub fn render_with_facts(
    records: &[SequencedRecord],
    selection: &Selection,
    options: StoryOptions,
    zone: Zone,
    facts: &RunFacts,
) -> String {
    let chosen = selected(records, selection);
    if chosen.is_empty() {
        return String::new();
    }
    text::render(&chosen, selection, options, zone, facts, None).0
}

/// The line that tells the usage of `run`: each part its CLI told, "not told" for a part it did not tell and for all
/// of them when the run has no row.
#[must_use]
pub fn usage_line(run: &RunId, usage: Option<&RunUsage>) -> String {
    let usage = usage.copied().unwrap_or_default();
    let tokens = |value: Option<u64>| value.map_or_else(|| "not told".to_owned(), |tokens| tokens.to_string());
    format!(
        "run {run} usage: context first {}, last {}; output {}; cost {} USD",
        tokens(usage.first_context),
        tokens(usage.last_context),
        tokens(usage.tokens_written),
        usage
            .cost_usd
            .map_or_else(|| "not told".to_owned(), |cost| format!("{cost:.6}")),
    )
}

/// The records of `selection`, each as one line of JSON, in chronological order without the text-only review ordering.
#[must_use]
pub fn json_lines(records: &[SequencedRecord], selection: &Selection) -> Vec<String> {
    selected(records, selection)
        .into_iter()
        .map(|record| json::record_json(record).to_string())
        .collect()
}

/// Why a bounded story render stopped before the end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoryStop {
    /// The text would exceed its byte budget.
    TooLarge,
    /// The caller cancelled the render.
    Cancelled,
}

/// The story as [`render_with_facts`] writes it, within `max_bytes` and cancelled when `cancelled` returns true.
///
/// # Errors
/// [`StoryStop`] when the text would pass `max_bytes` or `cancelled` returns true.
pub fn try_render_with_facts(
    records: &[SequencedRecord],
    selection: &Selection,
    options: StoryOptions,
    zone: Zone,
    facts: &RunFacts,
    max_bytes: usize,
    cancelled: impl Fn() -> bool + Send + Sync + 'static,
) -> Result<String, StoryStop> {
    let chosen = selected(records, selection);
    if chosen.is_empty() {
        return Ok(String::new());
    }
    let cancelled: Box<dyn Fn() -> bool + Send + Sync> = Box::new(cancelled);
    let (text, stop) = text::render(&chosen, selection, options, zone, facts, Some((max_bytes, cancelled)));
    stop.map_or(Ok(text), Err)
}

/// The records of `selection` as [`json_lines`] writes them, within `max_bytes` and cancelled when `cancelled` returns true.
///
/// # Errors
/// [`StoryStop`] when the text would pass `max_bytes` or `cancelled` returns true.
pub fn try_json_lines(
    records: &[SequencedRecord],
    selection: &Selection,
    max_bytes: usize,
    cancelled: impl Fn() -> bool,
) -> Result<String, StoryStop> {
    let mut text = String::new();
    for record in selected(records, selection) {
        if cancelled() {
            return Err(StoryStop::Cancelled);
        }
        let remaining = max_bytes.saturating_sub(text.len()).saturating_sub(1);
        let line = json_line_within(&json::record_json(record), remaining, &cancelled)?;
        text.push_str(&line);
        text.push('\n');
    }
    Ok(text)
}

/// One record as JSON within `max` bytes, stopping during serialization when it would pass `max` or `cancelled` returns
/// true.
#[expect(
    clippy::expect_used,
    reason = "a serde_json Value always serializes to UTF-8; the bounded writer only fails after setting its stop"
)]
fn json_line_within(value: &serde_json::Value, max: usize, cancelled: &dyn Fn() -> bool) -> Result<String, StoryStop> {
    /// Writes JSON into a buffer while it fits the budget and the render is not cancelled.
    struct Limited<'a> {
        /// The bytes written so far.
        out: Vec<u8>,
        /// The most bytes the line may take.
        max: usize,
        /// Whether the render was cancelled.
        cancelled: &'a dyn Fn() -> bool,
        /// Why writing stopped, if it did.
        stopped: Option<StoryStop>,
    }
    impl io::Write for Limited<'_> {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if self.stopped.is_none() && (self.cancelled)() {
                self.stopped = Some(StoryStop::Cancelled);
            }
            if self.stopped.is_none() && self.out.len().saturating_add(bytes.len()) > self.max {
                self.stopped = Some(StoryStop::TooLarge);
            }
            if self.stopped.is_some() {
                return Err(io::Error::other("the JSON line stopped"));
            }
            self.out.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut writer = Limited {
        out: Vec::new(),
        max,
        cancelled,
        stopped: None,
    };
    let result = serde_json::to_writer(&mut writer, value);
    if let Some(stop) = writer.stopped {
        return Err(stop);
    }
    result.expect("a serde_json Value always serializes into the bounded writer");
    Ok(String::from_utf8(writer.out).expect("serde_json writes UTF-8"))
}
