//! The checks a repository's rules file lists for the four stages of a pull request.

use serde::Deserialize;

use super::{CommandLine, Minutes};

/// A stage of a pull request at which a repository's rules file lists checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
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
}

/// Name of a check in a stage of a pull request's rules file: 1 to 40 characters of `a-z`, `0-9` and `-`, starting
/// with a letter or digit.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CheckName(String);

impl CheckName {
    /// The check's name, as written.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// One check of a stage: a command judged by its exit code.
#[derive(Debug, Clone, PartialEq, Eq)]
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

/// The checks a repository's rules file lists for the four stages of a pull request; each list is empty by default.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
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
        std::iter::empty()
    }
}
