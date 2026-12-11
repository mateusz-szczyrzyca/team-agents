//! The test census: the tests `cargo nextest` lists at one commit, and the tests the gate actually ran.
//!
//! The daemon lists the tests of the tip and of the round's merge base (`cargo nextest list --message-format json`)
//! and reads the `Summary [` line of the gate's captured output. A gate that passed but ran fewer tests than the tip
//! lists proves nothing about the tests it skipped, and a round that drops a test the base had takes coverage away
//! without touching a test file. Both rules are decided here, on plain data, so they can be checked as a table: this
//! module never runs a command and never reads a file.

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

/// One test `cargo nextest list` reports: its fully qualified name and whether it is ignored.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListedTest {
    /// The binary ID and test name, each quoted and escaped with Rust string debug syntax, separated by `::`.
    pub name: String,
    /// Whether the test is `#[ignore]`d: a plain run skips it.
    pub ignored: bool,
}

/// The tests `cargo nextest list` reported at one commit.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CensusList {
    /// The tests, in name order. Stored whole so the base's list can be kept between the gates of a base commit.
    tests: BTreeSet<ListedTest>,
}

impl CensusList {
    /// Builds a list from `tests`.
    #[must_use]
    pub fn new(tests: impl IntoIterator<Item = ListedTest>) -> Self {
        Self {
            tests: tests.into_iter().collect(),
        }
    }

    /// Parses the one JSON object `cargo nextest list --message-format json` prints.
    ///
    /// Every suite's test cases are merged; the fields of the object that are not a test are ignored, so a newer
    /// nextest that adds one still parses.
    ///
    /// # Errors
    /// [`ListParseError::Json`] if `text` is not that object.
    pub fn parse_nextest_list(text: &str) -> Result<Self, ListParseError> {
        let raw: RawNextestList = serde_json::from_str(text).map_err(|source| ListParseError::Json { source })?;
        let mut tests = BTreeSet::new();
        for (binary, suite) in raw.suites {
            for (name, case) in suite.testcases {
                tests.insert(ListedTest {
                    name: format!("{binary:?}::{name:?}"),
                    ignored: case.ignored,
                });
            }
        }
        Ok(Self { tests })
    }

    /// How many tests a plain run executes: the ones that are not ignored.
    #[must_use]
    pub fn runnable_count(&self) -> usize {
        self.tests.iter().filter(|test| !test.ignored).count()
    }

    /// The names of the listed tests, in name order.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.tests.iter().map(|test| test.name.as_str())
    }
}

/// Why the text of `cargo nextest list --message-format json` cannot be read as a test list.
#[derive(Debug, thiserror::Error)]
pub enum ListParseError {
    /// The text is not the JSON object nextest prints.
    #[error("the nextest test list is not the expected JSON object")]
    Json {
        /// The parser's reason, kept as the cause.
        #[source]
        source: serde_json::Error,
    },
}

/// The one JSON object of `cargo nextest list --message-format json`; only its test cases are read.
#[derive(Deserialize)]
struct RawNextestList {
    /// The suites nextest listed, by binary id.
    #[serde(rename = "rust-suites")]
    suites: BTreeMap<String, RawSuite>,
}

/// One suite of the nextest list.
#[derive(Deserialize)]
struct RawSuite {
    /// Its test cases, by name.
    testcases: BTreeMap<String, RawTestCase>,
}

/// One test case of the nextest list.
#[derive(Deserialize)]
struct RawTestCase {
    /// Whether the test is `#[ignore]`d.
    ignored: bool,
}

/// What a nextest `Summary [` line says about a test run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SummaryCounts {
    /// How many tests ran.
    pub ran: usize,
    /// How many tests were skipped (ignored, or filtered out).
    pub skipped: usize,
}

/// Why the gate's captured output does not hold exactly one nextest summary line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SummaryError {
    /// No line of the nextest form is in the output.
    #[error("the gate's output holds no nextest summary line")]
    Missing,
    /// More than one line of the nextest form is in the output: it cannot be told which run it belongs to.
    #[error("the gate's output holds more than one nextest summary line")]
    Ambiguous,
}

/// Reads the counts of the one nextest `Summary [` line in the gate's captured output.
///
/// A line counts only when it has nextest's whole form (`Summary [<duration>] <n> tests run: … <m> skipped`), so a
/// line that merely starts like one is not mistaken for it.
///
/// # Errors
/// [`SummaryError::Missing`] if there is no such line, [`SummaryError::Ambiguous`] if there is more than one.
pub fn summary_counts(captured: &str) -> Result<SummaryCounts, SummaryError> {
    let mut summaries = captured.lines().filter_map(nextest_summary);
    let only = summaries.next().ok_or(SummaryError::Missing)?;
    if summaries.next().is_some() {
        return Err(SummaryError::Ambiguous);
    }
    Ok(only)
}

/// Parses one line as a nextest summary, or `None` when it is not one.
fn nextest_summary(line: &str) -> Option<SummaryCounts> {
    let rest = line.trim_start().strip_prefix("Summary [")?;
    let (_, rest) = rest.split_once(']')?;
    let rest = rest.trim_start();
    let (ran, rest) = rest.split_once(" tests run").or_else(|| rest.split_once(" test run"))?;
    let ran = ran.trim().parse::<usize>().ok()?;
    let words = rest.split_whitespace().collect::<Vec<_>>();
    let skipped = words
        .windows(2)
        .rfind(|pair| pair.get(1) == Some(&"skipped"))
        .and_then(|pair| pair.first().copied())
        .and_then(|count| count.parse::<usize>().ok())?;
    Some(SummaryCounts { ran, skipped })
}

/// The count comparison of a gate's summary and the tip's runnable tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CountVerdict {
    /// The gate ran every test the tip lists as runnable.
    Complete {
        /// The tip's runnable tests.
        runnable: usize,
        /// How many the summary said were skipped.
        skipped: usize,
    },
    /// The gate's captured output holds no single nextest summary line.
    NoSummary(SummaryError),
    /// The gate ran a number of tests other than the tip's runnable ones.
    Mismatch {
        /// The tip's runnable tests.
        runnable: usize,
        /// How many the summary said ran.
        ran: usize,
        /// How many the summary said were skipped.
        skipped: usize,
    },
}

/// What the census found about a gate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CensusVerdict {
    /// The count comparison of the gate's summary and the tip's runnable tests.
    pub counts: CountVerdict,
    /// The names of the base's tests that the tip no longer lists, in name order.
    pub removed: Vec<String>,
}

/// Compares the base's and the tip's test lists with the gate's captured output.
#[must_use]
pub fn judge(base: &CensusList, tip: &CensusList, captured: &str) -> CensusVerdict {
    let runnable = tip.runnable_count();
    let counts = match summary_counts(captured) {
        Err(error) => CountVerdict::NoSummary(error),
        Ok(counts) if counts.ran == runnable => CountVerdict::Complete {
            runnable,
            skipped: counts.skipped,
        },
        Ok(counts) => CountVerdict::Mismatch {
            runnable,
            ran: counts.ran,
            skipped: counts.skipped,
        },
    };
    CensusVerdict {
        counts,
        removed: removed_tests(base, tip),
    }
}

/// The names of the tests in `base` that `tip` no longer lists: removed or renamed away.
#[must_use]
pub fn removed_tests(base: &CensusList, tip: &CensusList) -> Vec<String> {
    let tip_names = tip.names().collect::<BTreeSet<_>>();
    base.tests
        .iter()
        .filter(|test| !tip_names.contains(test.name.as_str()))
        .map(|test| test.name.clone())
        .collect()
}
