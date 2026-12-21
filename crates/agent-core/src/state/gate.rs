//! Gate results: what the repository's gate command said about a commit.

use std::num::NonZeroI32;

use serde::{Deserialize, Serialize};

use super::strict::strict_enum;
use super::values::{CommitId, Timestamp};
use crate::config::{AbsolutePath, CheckName};
use crate::kinds::{Keyword, UnknownKeyword};

/// How many digits of a commit ID a summary shows.
const SHORT_COMMIT_LEN: usize = 7;

/// The result of running the repository's gate on a commit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GateResult {
    /// The pinned commit checked out for the gate, independent of later live branch changes.
    pub head: CommitId,
    /// When the gate ended.
    pub finished_at: Timestamp,
    /// What it said.
    pub outcome: GateOutcome,
    /// The check of `before_pr_published` that ended the gate, when the gate command passed and a check failed or
    /// timed out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<CheckName>,
    /// The file with the gate's full output.
    pub log: AbsolutePath,
}

/// Whether the worktree held changes when the gate ran.
///
/// A gate that passes on a tree with changes says nothing about the commit: the changes were part of what ran.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Hash,
    serde::Serialize,
    serde::Deserialize,
    strum::Display,
    strum::EnumString,
    strum::IntoStaticStr,
    strum::VariantArray,
    strum::VariantNames,
)]
#[serde(try_from = "String", into = "&'static str")]
#[strum(serialize_all = "snake_case", parse_err_ty = UnknownKeyword, parse_err_fn = UnknownKeyword::of::<GateTree>)]
pub enum GateTree {
    /// Nothing was changed or untracked, and no merge was under way.
    Clean,
    /// Something was changed or untracked, or a merge was waiting to be committed.
    NotClean,
}

impl Keyword for GateTree {
    const WHAT: &'static str = "gate tree";
}

impl TryFrom<String> for GateTree {
    type Error = UnknownKeyword;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        text.parse()
    }
}

/// What the daemon recorded about one run of the gate: its result and the state of the tree it ran on.
///
/// The record is the only thing that may be trusted about a commit's gate: an agent's claim is not one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GateRecord {
    /// Whether the tree was clean.
    pub tree: GateTree,
    /// What the gate said about `result.head`.
    pub result: GateResult,
}

impl GateRecord {
    /// Whether the gate passed on a clean tree: a pass of the commit itself.
    #[must_use]
    pub fn counts_as_pass(&self) -> bool {
        self.tree == GateTree::Clean && self.result.outcome == GateOutcome::Passed
    }

    /// What the gate said, in a few words for a person: how it ended, on which commit, and, when it matters, that the
    /// tree was not clean. For example `passed at 26b65de`, `failed (exit 2) at 26b65de, tree not clean` or
    /// `failed in before_pr_published check spell (exit 3) at 26b65de`.
    #[must_use]
    pub fn summary(&self) -> String {
        let head: String = self.result.head.as_str().chars().take(SHORT_COMMIT_LEN).collect();
        let how = match (&self.result.check, self.result.outcome) {
            (Some(check), GateOutcome::Failed { exit_code }) => {
                format!("failed in before_pr_published check {check} (exit {exit_code})")
            }
            (Some(check), GateOutcome::TimedOut) => format!("timed out in before_pr_published check {check}"),
            (Some(check), GateOutcome::Passed) => format!("passed in before_pr_published check {check}"),
            (Some(check), outcome @ GateOutcome::TestCensusMismatch { .. }) => {
                format!("{} in before_pr_published check {check}", outcome.describe())
            }
            (None, outcome) => outcome.describe(),
        };
        let tree = match self.tree {
            GateTree::Clean => "",
            GateTree::NotClean => ", tree not clean",
        };
        format!("{how} at {head}{tree}")
    }
}

/// How the gate ended.
///
/// Deserialization refuses fields that the variant does not have.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GateOutcome {
    /// The command exited with 0: the commit may be reviewed.
    Passed,
    /// The command exited with a non-zero code.
    Failed {
        /// The exit code; never 0, which is a pass.
        exit_code: NonZeroI32,
    },
    /// The command ran longer than the configured gate timeout and was stopped.
    TimedOut,
    /// The captured nextest summary did not account for all runnable tests.
    TestCensusMismatch {
        /// The number of non-ignored tests listed at the judged commit.
        listed: usize,
        /// The run count, absent when there was no unique summary.
        ran: Option<usize>,
        /// The skipped count, absent when there was no unique summary.
        skipped: Option<usize>,
    },
}

impl GateOutcome {
    /// How the gate ended, in words for a person; an absent census count reads `unknown`, never a Rust `Option`.
    #[must_use]
    pub fn describe(&self) -> String {
        match *self {
            Self::Passed => "passed".to_owned(),
            Self::Failed { exit_code } => format!("failed (exit {exit_code})"),
            Self::TimedOut => "timed out".to_owned(),
            Self::TestCensusMismatch { listed, ran, skipped } => format!(
                "test_census_mismatch (listed {listed}, ran {}, skipped {})",
                count_or_unknown(ran),
                count_or_unknown(skipped)
            ),
        }
    }
}

/// A census count for a person: its number, or `unknown` when no unique summary gave it.
fn count_or_unknown(count: Option<usize>) -> String {
    count.map_or_else(|| "unknown".to_owned(), |count| count.to_string())
}

/// How a [`GateOutcome`] is read; see [`strict_enum!`].
#[derive(Deserialize)]
#[serde(remote = "GateOutcome", tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum GateOutcomeWire {
    /// See [`GateOutcome::Passed`].
    Passed,
    /// See [`GateOutcome::Failed`].
    Failed {
        /// See [`GateOutcome::Failed`].
        exit_code: NonZeroI32,
    },
    /// See [`GateOutcome::TimedOut`].
    TimedOut,
    /// See [`GateOutcome::TestCensusMismatch`].
    TestCensusMismatch {
        /// See [`GateOutcome::TestCensusMismatch`].
        listed: usize,
        /// See [`GateOutcome::TestCensusMismatch`].
        ran: Option<usize>,
        /// See [`GateOutcome::TestCensusMismatch`].
        skipped: Option<usize>,
    },
}

strict_enum!(GateOutcome, GateOutcomeWire);

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::state::fixtures::assert_refused;

    #[test]
    fn a_failed_gate_with_exit_code_zero_is_refused_when_read() {
        assert_refused::<GateOutcome>(&json!({"kind": "failed", "exit_code": 0}));
    }

    #[test]
    fn a_failed_gate_keeps_any_other_exit_code_the_way_it_was_written() {
        for code in [1, 2, 127, -1, i32::MIN, i32::MAX] {
            let value = json!({"kind": "failed", "exit_code": code});

            let outcome: GateOutcome = serde_json::from_value(value.clone()).unwrap();

            assert_eq!(serde_json::to_value(outcome).unwrap(), value);
        }
    }

    #[test]
    fn a_failed_gate_without_an_exit_code_is_refused_when_read() {
        assert_refused::<GateOutcome>(&json!({"kind": "failed"}));
    }

    const HEAD: &str = "26b65de7e4076596768ca96b48a7f94799c93874";

    fn record(tree: GateTree, outcome: GateOutcome) -> GateRecord {
        GateRecord {
            tree,
            result: GateResult {
                head: HEAD.parse().unwrap(),
                finished_at: "2026-11-13T09:30:00Z".parse().unwrap(),
                outcome,
                log: "/home/u/agents/tasks/task-1/gate-1.log".parse().unwrap(),
                check: None,
            },
        }
    }

    fn failed(code: i32) -> GateOutcome {
        GateOutcome::Failed {
            exit_code: NonZeroI32::new(code).unwrap(),
        }
    }

    #[test]
    fn a_record_counts_as_a_pass_only_when_the_gate_passed_on_a_clean_tree() {
        let cases = [
            (GateTree::Clean, GateOutcome::Passed, true),
            (GateTree::NotClean, GateOutcome::Passed, false),
            (GateTree::Clean, failed(2), false),
            (GateTree::NotClean, failed(2), false),
            (GateTree::Clean, GateOutcome::TimedOut, false),
            (GateTree::NotClean, GateOutcome::TimedOut, false),
        ];

        for (tree, outcome, expected) in cases {
            assert_eq!(record(tree, outcome).counts_as_pass(), expected, "{tree} {outcome:?}");
        }
    }

    #[test]
    fn a_summary_says_how_the_gate_ended_at_which_commit_and_that_the_tree_was_not_clean() {
        let cases = [
            (GateTree::Clean, GateOutcome::Passed, "passed at 26b65de"),
            (
                GateTree::NotClean,
                GateOutcome::Passed,
                "passed at 26b65de, tree not clean",
            ),
            (GateTree::Clean, failed(2), "failed (exit 2) at 26b65de"),
            (
                GateTree::NotClean,
                failed(-9),
                "failed (exit -9) at 26b65de, tree not clean",
            ),
            (GateTree::Clean, GateOutcome::TimedOut, "timed out at 26b65de"),
        ];

        for (tree, outcome, expected) in cases {
            assert_eq!(record(tree, outcome).summary(), expected);
        }
    }

    #[test]
    fn a_summary_names_the_failed_before_pr_published_check() {
        let check: CheckName = "spell".parse().unwrap();

        let mut failed_check = record(GateTree::Clean, failed(3));
        failed_check.result.check = Some(check.clone());
        assert_eq!(
            failed_check.summary(),
            "failed in before_pr_published check spell (exit 3) at 26b65de"
        );

        let mut timed_out_check = record(GateTree::Clean, GateOutcome::TimedOut);
        timed_out_check.result.check = Some(check.clone());
        assert_eq!(
            timed_out_check.summary(),
            "timed out in before_pr_published check spell at 26b65de"
        );

        let mut not_clean = record(GateTree::NotClean, failed(3));
        not_clean.result.check = Some(check);
        assert_eq!(
            not_clean.summary(),
            "failed in before_pr_published check spell (exit 3) at 26b65de, tree not clean"
        );
    }

    #[test]
    fn a_record_with_a_failed_check_writes_it_and_omits_an_absent_check() {
        let mut with_check = record(GateTree::Clean, failed(3));
        with_check.result.check = Some("spell".parse().unwrap());
        let value = serde_json::to_value(&with_check).unwrap();
        assert_eq!(value["result"]["check"], json!("spell"));
        assert_eq!(serde_json::from_value::<GateRecord>(value).unwrap(), with_check);

        let without_check = record(GateTree::Clean, GateOutcome::Passed);
        let value = serde_json::to_value(&without_check).unwrap();
        assert!(value["result"].get("check").is_none());
    }

    #[test]
    fn a_census_mismatch_summary_writes_the_counts_as_numbers_or_unknown() {
        let cases = [
            (Some(1), Some(1), "ran 1, skipped 1"),
            (None, None, "ran unknown, skipped unknown"),
        ];

        for (ran, skipped, expected) in cases {
            let outcome = GateOutcome::TestCensusMismatch {
                listed: 2,
                ran,
                skipped,
            };

            assert_eq!(
                record(GateTree::Clean, outcome).summary(),
                format!("test_census_mismatch (listed 2, {expected}) at 26b65de")
            );
        }
    }

    #[test]
    fn a_record_is_written_with_its_tree_and_its_result_and_read_back_equal() {
        let original = record(GateTree::NotClean, GateOutcome::Passed);

        let value = serde_json::to_value(&original).unwrap();

        assert_eq!(
            value,
            json!({
                "tree": "not_clean",
                "result": {
                    "head": HEAD,
                    "finished_at": "2026-11-13T09:30:00Z",
                    "outcome": {"kind": "passed"},
                    "log": "/home/u/agents/tasks/task-1/gate-1.log"
                }
            })
        );
        assert_eq!(serde_json::from_value::<GateRecord>(value).unwrap(), original);
    }

    #[test]
    fn a_record_with_an_unknown_tree_or_field_is_refused_when_read() {
        let good = serde_json::to_value(record(GateTree::Clean, GateOutcome::Passed)).unwrap();
        let mut unknown_tree = good.clone();
        unknown_tree["tree"] = json!("tidy");
        let mut extra = good.clone();
        extra["extra"] = json!(1);
        let mut missing = good;
        missing.as_object_mut().unwrap().remove("tree");

        for bad in [unknown_tree, extra, missing] {
            assert_refused::<GateRecord>(&bad);
        }
    }
}
