//! The checks a repository's rules file lists for the four stages of a pull request.

use std::collections::HashSet;
use std::fmt;
use std::num::NonZeroU32;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use super::{CommandLine, InvalidValue, Minutes, ValueRule, check_text, text_value};

/// Longest check name, in bytes.
const MAX_CHECK_NAME_LEN: usize = 40;

/// Most checks one stage may list.
const MAX_STAGE_CHECKS: usize = 10;

/// Longest timeout of one stage check, in minutes.
const MAX_STAGE_CHECK_TIMEOUT_MINUTES: u32 = 240;

/// Timeout of one stage check when `timeout_minutes` is absent, in minutes.
const DEFAULT_STAGE_CHECK_TIMEOUT_MINUTES: i64 = 10;

/// A stage of a pull request at which a repository's rules file lists checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StageName {
    /// Checks run inside every gate, after `[repo] gate` passed.
    BeforePrPublished,
    /// Checks run right after a pull request is opened or a fix pass is pushed.
    AfterPrPublished,
    /// Checks run right before the GitHub merge.
    BeforePrMerged,
    /// Checks run right after the merge.
    AfterPrMerged,
}

impl StageName {
    /// All four stages, in the order of the rules file.
    pub const ALL: [Self; 4] = [
        Self::BeforePrPublished,
        Self::AfterPrPublished,
        Self::BeforePrMerged,
        Self::AfterPrMerged,
    ];

    /// The key of this stage in `[repo.stages]`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::BeforePrPublished => "before_pr_published",
            Self::AfterPrPublished => "after_pr_published",
            Self::BeforePrMerged => "before_pr_merged",
            Self::AfterPrMerged => "after_pr_merged",
        }
    }
}

/// Name of a check in a stage of a pull request's rules file: 1 to 40 characters of `a-z`, `0-9` and `-`, starting
/// with a letter or digit.
///
/// Refused, with the [`ValueRule`] it breaks: the empty text, a longer one, a `-` first and any other character.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Deserialize)]
#[serde(try_from = "String")]
pub struct CheckName(String);

/// Checks that `text` is a valid stage check name.
fn check_check_name(text: &str) -> Result<(), InvalidValue> {
    check_text("check `name`", text, MAX_CHECK_NAME_LEN, |c| {
        c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'
    })?;
    if text.starts_with('-') {
        return Err(InvalidValue {
            what: "check `name`",
            value: text.to_owned(),
            rule: ValueRule::StartsWithHyphen,
        });
    }
    Ok(())
}

/// Keeps a check name as it is.
fn keep_check_name(text: String) -> String {
    text
}

text_value!(CheckName, check_check_name, keep_check_name);

/// Why the checks of `[repo.stages]` are refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
enum InvalidStages {
    /// A check's `timeout_minutes` is outside 1 to 240.
    #[error("`timeout_minutes` in a [repo.stages] check must be from 1 to 240, not {value}")]
    Timeout {
        /// The refused number of minutes.
        value: i64,
    },
    /// A stage lists two checks with the same `name`.
    #[error("stage `{stage}` lists the check `name` {name:?} twice")]
    DuplicateName {
        /// The key of the stage that repeats the name.
        stage: &'static str,
        /// The repeated check name.
        name: CheckName,
    },
    /// A stage lists more checks than allowed.
    #[error("stage `{stage}` has {count} checks, at most {max} allowed")]
    TooMany {
        /// The key of the stage with too many checks.
        stage: &'static str,
        /// How many checks the stage lists.
        count: usize,
        /// The most checks one stage may list.
        max: usize,
    },
}

/// One check of a stage: a command judged by its exit code.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "RawStageCheck")]
pub struct StageCheck {
    /// The name of the check, unique within its stage.
    name: CheckName,
    /// The command line run in the verification checkout; exit code 0 passes.
    run: CommandLine,
    /// How long the check may run before it is stopped and counts as failed.
    timeout: Minutes,
}

impl StageCheck {
    /// The check's name, unique within its stage.
    #[must_use]
    pub fn name(&self) -> &CheckName {
        &self.name
    }

    /// The command line run in the verification checkout; exit code 0 passes.
    #[must_use]
    pub fn run(&self) -> &CommandLine {
        &self.run
    }

    /// How long the check may run before it is stopped and counts as failed.
    #[must_use]
    pub fn timeout(&self) -> Minutes {
        self.timeout
    }
}

/// One check as the rules file spells it, before the timeout bounds are checked.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawStageCheck {
    /// The `name` key.
    name: CheckName,
    /// The `run` command line.
    run: CommandLine,
    /// The `timeout_minutes` key; ten minutes when absent.
    #[serde(default = "default_stage_check_timeout")]
    timeout_minutes: i64,
}

/// The default of `timeout_minutes` in a stage check.
const fn default_stage_check_timeout() -> i64 {
    DEFAULT_STAGE_CHECK_TIMEOUT_MINUTES
}

impl TryFrom<RawStageCheck> for StageCheck {
    type Error = InvalidStages;

    fn try_from(raw: RawStageCheck) -> Result<Self, Self::Error> {
        if !(1..=i64::from(MAX_STAGE_CHECK_TIMEOUT_MINUTES)).contains(&raw.timeout_minutes) {
            return Err(InvalidStages::Timeout {
                value: raw.timeout_minutes,
            });
        }
        let Ok(timeout) = u32::try_from(raw.timeout_minutes) else {
            return Err(InvalidStages::Timeout {
                value: raw.timeout_minutes,
            });
        };
        let timeout = NonZeroU32::new(timeout).ok_or(InvalidStages::Timeout {
            value: raw.timeout_minutes,
        })?;
        Ok(Self {
            name: raw.name,
            run: raw.run,
            timeout: Minutes::literal(timeout),
        })
    }
}

/// The four stage lists as the rules file spells them, before the checks are validated together.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct RawStages {
    /// Checks run inside every gate, after `[repo] gate` passed.
    before_pr_published: Vec<StageCheck>,
    /// Checks run right after a pull request is opened or a fix pass is pushed.
    after_pr_published: Vec<StageCheck>,
    /// Checks run right before the GitHub merge.
    before_pr_merged: Vec<StageCheck>,
    /// Checks run right after the merge.
    after_pr_merged: Vec<StageCheck>,
}

/// The checks a repository's rules file lists for the four stages of a pull request; each list is empty by default.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(try_from = "RawStages")]
pub struct Stages {
    /// Checks run inside every gate, after `[repo] gate` passed.
    before_pr_published: Vec<StageCheck>,
    /// Checks run right after a pull request is opened or a fix pass is pushed.
    after_pr_published: Vec<StageCheck>,
    /// Checks run right before the GitHub merge.
    before_pr_merged: Vec<StageCheck>,
    /// Checks run right after the merge.
    after_pr_merged: Vec<StageCheck>,
}

impl TryFrom<RawStages> for Stages {
    type Error = InvalidStages;

    fn try_from(raw: RawStages) -> Result<Self, Self::Error> {
        Ok(Self {
            before_pr_published: check_stage(StageName::BeforePrPublished, raw.before_pr_published)?,
            after_pr_published: check_stage(StageName::AfterPrPublished, raw.after_pr_published)?,
            before_pr_merged: check_stage(StageName::BeforePrMerged, raw.before_pr_merged)?,
            after_pr_merged: check_stage(StageName::AfterPrMerged, raw.after_pr_merged)?,
        })
    }
}

/// Checks the number of checks of `stage` and that their names are unique within it.
fn check_stage(stage: StageName, checks: Vec<StageCheck>) -> Result<Vec<StageCheck>, InvalidStages> {
    if checks.len() > MAX_STAGE_CHECKS {
        return Err(InvalidStages::TooMany {
            stage: stage.as_str(),
            count: checks.len(),
            max: MAX_STAGE_CHECKS,
        });
    }
    let mut seen = HashSet::with_capacity(checks.len());
    for check in &checks {
        if !seen.insert(check.name()) {
            return Err(InvalidStages::DuplicateName {
                stage: stage.as_str(),
                name: check.name().clone(),
            });
        }
    }
    Ok(checks)
}

impl Stages {
    /// The checks of `stage`, in the order the rules file lists them.
    #[must_use]
    pub fn checks(&self, stage: StageName) -> &[StageCheck] {
        match stage {
            StageName::BeforePrPublished => &self.before_pr_published,
            StageName::AfterPrPublished => &self.after_pr_published,
            StageName::BeforePrMerged => &self.before_pr_merged,
            StageName::AfterPrMerged => &self.after_pr_merged,
        }
    }

    /// All four stages with their checks, in the order of the rules file.
    pub fn iter(&self) -> impl Iterator<Item = (StageName, &[StageCheck])> + '_ {
        StageName::ALL.into_iter().map(|stage| (stage, self.checks(stage)))
    }
}
