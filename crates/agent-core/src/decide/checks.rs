//! The checks before a review: the facts of a round's diff in, the issues out.
//!
//! The daemon reads the facts from git — what changed from the merge base with the base branch to the head, the commits
//! on the way, the lines they added and the pull request's description — and [`assess`] turns them into [`Issue`]s with
//! no model and no I/O. What is a test, what is production code and what judges a round comes from the repository's
//! [`Checks`] table; nothing here names a repository or its layout.
//!
//! The rules, each of them one function of the facts:
//!
//! - **An existing test file changed other than by added lines**, removed or renamed ([`Issue::TestChanged`]): only the
//!   human may allow it.
//! - **A test that the round's merge base listed and the tip no longer does** ([`Issue::RemovedTest`]): the gate counts
//!   the tests and sends the round back as for a changed existing test, naming it; only the human may allow it.
//! - **A protected file changed** ([`Issue::ProtectedChanged`]): only the human may allow it.
//! - **A test file that a `RED:` commit touched has lines removed or replaced by a later commit**
//!   ([`Issue::RedTestEdited`], TDD-14), unless that commit touches test files only, its subject starts with
//!   `TEST-FIX:` and the pull request's description names it under `## Tests changed after RED`.
//! - **The round changes production code and adds no line to a test file** ([`Issue::NoTests`], TDD-1), unless a commit
//!   of the round says `Test-First: not possible — <reason>`.
//! - **A commit that changes production code comes before the `RED:` commit with the tests** ([`Issue::CodeBeforeRed`],
//!   TDD-1): it is not a `RED:` commit and has none among its ancestors in the round, unless `NoTests` holds the round
//!   back already or a commit of the round says `Test-First: not possible — <reason>`. Code pushed to `origin` before
//!   its `RED:` commit is not an issue once a `RED:` commit with test lines comes after it.
//! - **An added line that skips a test, suppresses a lint or asks whether the code runs under test**
//!   ([`Issue::Marker`], TDD-11, LINT-3, TDD-12), in a file the description does not name; the markers are a built-in
//!   table per file extension ([`markers`]).
//!
//! A test module inside a source file is not a test file for `TestChanged` or `RedTestEdited` (it stays with the
//! reviewers), though a `RED:` commit that puts lines into a trailing `#[cfg(test)]` module of a Rust file counts as
//! a test for `NoTests` and `CodeBeforeRed`.
//!
//! The issues of the first two rules are [`Judge::Human`]'s: the team cannot allow them. The others are the team's to
//! fix, and the human's to allow when the team cannot.

use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::config::Checks;
use crate::repo_path::RepoPath;
use crate::state::CommitId;

pub mod commits;
pub mod inline;
pub mod markers;
pub mod release;
pub mod versions;

pub use versions::{CrateVersion, DirVersions, TargetVersion};

/// What a subject starts with when its commit is the first half of a test-first cycle.
pub const RED_PREFIX: &str = "RED:";

/// What a subject starts with when its commit corrects a test that a `RED:` commit committed (TDD-14).
pub(crate) const TEST_FIX_PREFIX: &str = "TEST-FIX:";

/// The heading of the section of a pull request's description that names the `TEST-FIX:` commits, in lowercase.
const TEST_FIX_HEADING: &str = "## tests changed after red";

/// What a line of a commit message says when the change cannot have its test first; the reason follows after a dash.
const TEST_FIRST_NOT_POSSIBLE: &str = "Test-First: not possible";

/// The dashes that may stand between [`TEST_FIRST_NOT_POSSIBLE`] and its reason.
const REASON_DASHES: [char; 3] = ['\u{2014}', '\u{2013}', '-'];

/// The fewest digits of a commit ID that name the commit in a description: git's own shortest abbreviation.
const MIN_ABBREVIATION: usize = 7;

/// How a file differs between two commits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// The file is new.
    Added,
    /// The file has other contents.
    Modified,
    /// The file is gone.
    Deleted,
    /// The file moved; it may have other contents too.
    Renamed {
        /// Where it was.
        from: RepoPath,
    },
}

/// How many lines a change added and took away.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lines {
    /// A text file.
    Text {
        /// Lines the change added.
        added: u32,
        /// Lines the change removed; a replaced line counts as one added and one removed.
        removed: u32,
    },
    /// A binary file: git counts no lines.
    Binary,
}

/// One changed file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileChange {
    /// The file's path after the change; for a deleted file, where it was.
    pub path: RepoPath,
    /// How it changed.
    pub change: Change,
    /// What the change did to its lines.
    pub lines: Lines,
}

/// Whether an allowance the human gave for a file still holds after the change `change` made to it, given the text of the
/// lines the change added (`added`). Such an allowance holds only while the file gains lines, and no added line weakens a test.
#[must_use]
pub fn allowance_holds(change: &FileChange, added: &[&str]) -> bool {
    let gains_lines_only = matches!(
        (&change.change, change.lines),
        (Change::Modified, Lines::Text { added: gained, removed: 0 }) if gained > 0
    );
    gains_lines_only && !adds_weakening(added)
}

/// Whether an allowance of a test file still holds after the round changed it, although the file no longer only gains lines.
/// `taken_out_at_allowance` are the base lines the file lost when the human allowed it, `taken_out_now` the base lines it
/// loses against its current merge base, and `added_since` the lines it gained since. The allowance is kept when the round
/// takes out no base line beyond those at the allowance (counted as a multiset: a line taken out twice needs two at the
/// allowance) and no line it gained since weakens a test.
#[must_use]
pub fn allowance_kept(taken_out_at_allowance: &[&str], taken_out_now: &[&str], added_since: &[&str]) -> bool {
    // How many base lines the human allowed to be taken out, per line text; each one covers one line taken out now.
    let mut allowed: BTreeMap<&str, usize> = BTreeMap::new();
    for line in taken_out_at_allowance {
        let count = allowed.entry(line).or_default();
        *count = count.saturating_add(1);
    }
    let within_allowed = taken_out_now.iter().all(|line| match allowed.get_mut(line) {
        Some(count) if *count > 0 => {
            *count -= 1;
            true
        }
        _ => false,
    });
    within_allowed && !adds_weakening(added_since)
}

/// Text that an added line may carry to weaken a test: the test is skipped, compiled out, returns early or is marked
/// to panic. An allowance does not hold for a file whose added lines contain one of them.
const WEAKENING_MARKERS: [&str; 5] = ["#[ignore", "#[cfg(", "return;", "return Ok(())", "should_panic"];

/// Whether one of the added lines `added` carries a [`WEAKENING_MARKERS`] text: the single rule both allowance checks use.
fn adds_weakening(added: &[&str]) -> bool {
    added
        .iter()
        .any(|line| WEAKENING_MARKERS.iter().any(|marker| line.contains(marker)))
}

/// One commit of the round with the files it changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitFacts {
    /// The commit.
    pub id: CommitId,
    /// Its parents; none for a commit with no history.
    pub parents: Vec<CommitId>,
    /// The first line of its message.
    pub subject: String,
    /// The rest of its message.
    pub body: String,
    /// The files it changed against its first parent; none for a merge. A rename is a deletion and an addition here.
    pub files: Vec<FileChange>,
    /// For a merge, the files it changed against each of its parents, in the order of `parents`: what reached that
    /// parent's side through the merge, and what its resolution changed. Empty for a commit with one parent or none.
    pub merge_files: Vec<Vec<FileChange>>,
    /// For a two-parent merge, changes its resolution made beyond the automatic merge; conflicted paths retain
    /// their first-parent changes. `None` means not read, including octopus merges and legacy facts.
    pub merge_own: Option<Vec<FileChange>>,
}

/// One line a round added to a file, for the markers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddedLine {
    /// The file.
    pub path: RepoPath,
    /// The line's number in the file at the head, counted from 1.
    pub number: u32,
    /// The line's text, without its line break.
    pub text: String,
}

/// One line of a file at the head that the round did not change, near a line it added: the rest of an attribute that
/// rustfmt wrapped over lines, when only one of them is new.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnchangedLine {
    /// The file.
    pub path: RepoPath,
    /// The line's number in the file at the head, counted from 1.
    pub number: u32,
    /// The line's text, without its line break.
    pub text: String,
}

/// A `RED:` commit of the round that added at least one line to the trailing `#[cfg(test)]` module of a Rust file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineTest {
    /// The `RED:` commit.
    pub commit: CommitId,
    /// The Rust file whose inline test module gained lines in `commit`.
    pub path: RepoPath,
}

/// What the checks look at: the round's diff and its commits.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RoundFacts {
    /// The files that differ between the merge base and the head.
    pub files: Vec<FileChange>,
    /// The commits from the merge base to the head, oldest first: a commit comes after its parents.
    pub commits: Vec<CommitFacts>,
    /// The lines the round added to the files that have markers: by extension, or a Cargo manifest
    /// ([`markers::scans_file`]).
    pub added: Vec<AddedLine>,
    /// The description of the pull request; empty when there is none yet.
    pub description: String,
    /// The files whose mode (an executable bit) differs between the merge base and the head, by their path at the head.
    pub mode_changed: Vec<RepoPath>,
    /// The `RED:` commits of the round that added lines to an inline `#[cfg(test)]` module of a Rust file.
    pub inline_tests: Vec<InlineTest>,
}

/// What the checks found wrong with a round.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Issue {
    /// An existing test file was changed other than by added lines.
    TestChanged {
        /// The file as it was at the merge base.
        path: RepoPath,
        /// What was done to it.
        how: TestChange,
    },
    /// A test that the merge base listed and the tip no longer does: the gate's census found it gone.
    RemovedTest {
        /// The test's name as `cargo nextest list` prints it.
        name: String,
    },
    /// A protected file was changed.
    ProtectedChanged {
        /// The file; where it was, when it moved.
        path: RepoPath,
        /// What was done to it.
        change: Touch,
    },
    /// A commit removed or replaced lines of a test file that a `RED:` commit of the round touched.
    RedTestEdited {
        /// The test file.
        path: RepoPath,
        /// The `RED:` commit that touched it.
        red: CommitId,
        /// The later commit that took lines out of it.
        edit: CommitId,
    },
    /// The round changes production code and adds no line to a test file.
    NoTests,
    /// A commit of the round changes production code and has no `RED:` commit with test lines among its ancestors in
    /// the round.
    CodeBeforeRed {
        /// The first such commit, oldest first.
        commit: CommitId,
    },
    /// Added lines that skip a test, suppress a lint or ask whether the code runs under test.
    Marker {
        /// The file.
        path: RepoPath,
        /// Which kind of marker.
        marker: markers::Marker,
        /// The first line that has one.
        line: u32,
        /// How many lines of the file have one.
        count: u32,
    },
    /// The round changes the code of a versioned directory and does not raise its version by one minor.
    VersionNotRaised {
        /// The directory.
        dir: RepoPath,
        /// The version it is raised from: at the merge base, or at the tip of the target branch when that one is newer.
        base: CrateVersion,
        /// Its version at the head.
        head: CrateVersion,
    },
    /// The round changes a version of a directory and nothing else in it but tests.
    VersionRaisedWithoutChange {
        /// The directory.
        dir: RepoPath,
    },
    /// A code-changing per-item round has no changed release fragment.
    ReleaseFragmentMissing {
        /// The fragment the agent must write.
        fragment: RepoPath,
        /// The release history the harness writes at merge time.
        whatsnew: RepoPath,
    },
    /// The release fragment has an invalid heading or bullet.
    ReleaseFragmentInvalid {
        /// The fragment to correct.
        fragment: RepoPath,
        /// One-based line of the syntax error.
        line: usize,
        /// The parser's precise grammar violation.
        reason: crate::fragment::FragmentReason,
    },
    /// Fragment tags differ from the code-changing crates.
    ReleaseFragmentTags {
        /// The fragment to correct.
        fragment: RepoPath,
        /// Changed crates absent from the notes.
        missing: Vec<String>,
        /// Tags present without corresponding code changes.
        extra: Vec<String>,
    },
    /// A release fragment on a branch that changes the code of no versioned crate: no merge can release it.
    ReleaseFragmentWithoutCode {
        /// The fragment to remove.
        fragment: RepoPath,
    },
    /// The round edited a release file owned by the harness.
    ReleaseFileTouched {
        /// The release history or file containing a workspace package version.
        path: RepoPath,
    },
}

/// What was done to an existing test file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TestChange {
    /// It was deleted.
    Deleted,
    /// It was renamed.
    Renamed {
        /// Where it is now.
        to: RepoPath,
    },
    /// Lines were removed or replaced.
    Edited {
        /// How many lines were taken out.
        removed: u32,
    },
    /// A binary file was replaced.
    EditedBinary,
    /// Its mode (an executable bit) changed, and its lines are the same or only gained some.
    ModeChanged,
}

/// What was done to a protected file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::Display)]
#[strum(serialize_all = "snake_case")]
pub enum Touch {
    /// It was added.
    Added,
    /// Its contents changed.
    Modified,
    /// It was deleted.
    Deleted,
    /// It was renamed.
    Renamed,
}

/// Who can allow an issue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Judge {
    /// The team can: it fixes the round, or says why in the commits or the description.
    Team,
    /// Only the human can.
    Human,
}

/// What an issue is about: what the human allows or refuses, and what is recorded for the item when they allow it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Subject {
    /// A file.
    Path(RepoPath),
    /// A test that the round's merge base listed and the tip no longer does: the name as `cargo nextest list` prints it.
    RemovedTest {
        /// The test's name.
        name: String,
    },
    /// That the round has no tests for the code it changes.
    NoTests,
    /// That the round committed production code before the `RED:` commit with its tests: one decision for the round.
    CodeBeforeRed,
    /// A test that one commit of the round took lines out of: the commit is in the branch for good, so what the human
    /// says about it holds for the item whatever else happens to the round.
    Commit {
        /// The commit that took the lines out.
        commit: CommitId,
        /// The test it edited.
        path: RepoPath,
    },
}

/// How many leading characters of a commit ID name it in a subject's text.
const SHORT_COMMIT_CHARS: usize = 7;

impl Subject {
    /// The subject's name as `agent status` shows it.
    #[must_use]
    pub fn text(&self) -> String {
        match self {
            Self::Path(path) => format!("`{path}`"),
            Self::RemovedTest { name } => format!("the test `{name}`"),
            Self::NoTests => "no tests for the code the round changes".to_owned(),
            Self::CodeBeforeRed => "code before the `RED:` commit with its test".to_owned(),
            Self::Commit { commit, path } => {
                let short: String = commit.as_str().chars().take(SHORT_COMMIT_CHARS).collect();
                format!("commit {short} in `{path}`")
            }
        }
    }
}

impl FileChange {
    /// Whether the change takes lines out of the file: removes or replaces some, deletes it or replaces a binary file.
    #[must_use]
    pub const fn takes_lines_out(&self) -> bool {
        match (&self.change, self.lines) {
            (Change::Deleted, _) | (_, Lines::Text { removed: 1.., .. }) => true,
            (Change::Added, Lines::Binary) | (_, Lines::Text { removed: 0, .. }) => false,
            (_, Lines::Binary) => true,
        }
    }

    /// Whether the change puts at least one line into the file.
    #[must_use]
    pub const fn puts_lines_in(&self) -> bool {
        matches!(self.lines, Lines::Text { added: 1.., .. })
    }
}

/// A finding's kind, independent of its path, counts and commit IDs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IssueKind {
    /// Existing test changes retain the specific change kind, but not its payload.
    TestChanged(std::mem::Discriminant<TestChange>),
    /// A test of the base that the tip no longer lists, whatever its name.
    RemovedTest,
    /// A protected path was changed.
    ProtectedChanged,
    /// A test frozen by RED was edited.
    RedTestEdited,
    /// Production code lacks tests.
    NoTests,
    /// Production code was committed before a `RED:` commit with tests.
    CodeBeforeRed,
    /// Each marker kind has its own question.
    Marker(markers::Marker),
    /// A version that code changes did not raise.
    VersionNotRaised,
    /// A version raised with no change to raise it for.
    VersionRaisedWithoutChange,
    /// The fragment is missing.
    ReleaseFragmentMissing,
    /// The fragment cannot be parsed.
    ReleaseFragmentInvalid,
    /// The fragment names the wrong changed crates.
    ReleaseFragmentTags,
    /// A fragment where no crate's code changed.
    ReleaseFragmentWithoutCode,
    /// A harness-owned release file was changed.
    ReleaseFileTouched,
}

impl Issue {
    /// The task header that permits this path change; markers and missing tests always need their own decision.
    #[must_use]
    pub fn allowed_beforehand<'a>(
        &self,
        allowances: &'a [crate::task_allowance::TaskAllowance],
    ) -> Option<&'a crate::task_allowance::TaskAllowance> {
        let path = match self {
            Self::RemovedTest { name } => return allowance_for_name(allowances, name),
            Self::TestChanged { path, .. } | Self::ProtectedChanged { path, .. } | Self::RedTestEdited { path, .. } => {
                path
            }
            Self::NoTests
            | Self::CodeBeforeRed { .. }
            | Self::Marker { .. }
            | Self::VersionNotRaised { .. }
            | Self::VersionRaisedWithoutChange { .. }
            | Self::ReleaseFragmentMissing { .. }
            | Self::ReleaseFragmentInvalid { .. }
            | Self::ReleaseFragmentTags { .. }
            | Self::ReleaseFragmentWithoutCode { .. }
            | Self::ReleaseFileTouched { .. } => return None,
        };
        allowances.iter().find(|allowance| allowance.matches(path))
    }

    /// The kind used to group questions, together with [`Self::judge`].
    #[must_use]
    pub fn kind(&self) -> IssueKind {
        match self {
            Self::TestChanged { how, .. } => IssueKind::TestChanged(std::mem::discriminant(how)),
            Self::RemovedTest { .. } => IssueKind::RemovedTest,
            Self::ProtectedChanged { .. } => IssueKind::ProtectedChanged,
            Self::RedTestEdited { .. } => IssueKind::RedTestEdited,
            Self::NoTests => IssueKind::NoTests,
            Self::CodeBeforeRed { .. } => IssueKind::CodeBeforeRed,
            Self::Marker { marker, .. } => IssueKind::Marker(*marker),
            Self::VersionNotRaised { .. } => IssueKind::VersionNotRaised,
            Self::VersionRaisedWithoutChange { .. } => IssueKind::VersionRaisedWithoutChange,
            Self::ReleaseFragmentMissing { .. } => IssueKind::ReleaseFragmentMissing,
            Self::ReleaseFragmentInvalid { .. } => IssueKind::ReleaseFragmentInvalid,
            Self::ReleaseFragmentTags { .. } => IssueKind::ReleaseFragmentTags,
            Self::ReleaseFragmentWithoutCode { .. } => IssueKind::ReleaseFragmentWithoutCode,
            Self::ReleaseFileTouched { .. } => IssueKind::ReleaseFileTouched,
        }
    }

    /// Who can allow the issue.
    #[must_use]
    pub const fn judge(&self) -> Judge {
        match self {
            Self::TestChanged { .. } | Self::RemovedTest { .. } | Self::ProtectedChanged { .. } => Judge::Human,
            Self::RedTestEdited { .. }
            | Self::NoTests
            | Self::CodeBeforeRed { .. }
            | Self::Marker { .. }
            | Self::VersionNotRaised { .. }
            | Self::VersionRaisedWithoutChange { .. }
            | Self::ReleaseFragmentMissing { .. }
            | Self::ReleaseFragmentInvalid { .. }
            | Self::ReleaseFragmentTags { .. }
            | Self::ReleaseFragmentWithoutCode { .. }
            | Self::ReleaseFileTouched { .. } => Judge::Team,
        }
    }

    /// What the issue is about.
    #[must_use]
    pub fn subject(&self) -> Subject {
        match self {
            Self::TestChanged { path, .. }
            | Self::ProtectedChanged { path, .. }
            | Self::RedTestEdited { path, .. }
            | Self::Marker { path, .. }
            | Self::ReleaseFileTouched { path } => Subject::Path(path.clone()),
            Self::VersionNotRaised { dir, .. } | Self::VersionRaisedWithoutChange { dir } => Subject::Path(dir.clone()),
            Self::ReleaseFragmentMissing { fragment, .. }
            | Self::ReleaseFragmentInvalid { fragment, .. }
            | Self::ReleaseFragmentTags { fragment, .. }
            | Self::ReleaseFragmentWithoutCode { fragment } => Subject::Path(fragment.clone()),
            Self::RemovedTest { name } => Subject::RemovedTest { name: name.clone() },
            Self::NoTests => Subject::NoTests,
            Self::CodeBeforeRed { .. } => Subject::CodeBeforeRed,
        }
    }
}

/// The task allowance that covers the removed test `name`, or `None` when none does.
///
/// A test name is not a path, but an `Allow:` line matches it the same way: `*` and `?` over its `/`-separated
/// segments, anchored at the root, so `Allow: tests::*` covers `tests::a_record_is_kept`. A name that cannot be a
/// root-relative path is covered by no allowance; the human's answer still allows it.
fn allowance_for_name<'a>(
    allowances: &'a [crate::task_allowance::TaskAllowance],
    name: &str,
) -> Option<&'a crate::task_allowance::TaskAllowance> {
    let path = name_path(name).parse::<RepoPath>().ok()?;
    allowances.iter().find(|allowance| allowance.matches(&path))
}

/// The test path of a name the census lists as `"binary"::"path"`; any other name is its own path.
///
/// The binary is left out because a person writes the test's path in an `Allow:` line, not the binary of the test.
fn name_path(name: &str) -> &str {
    name.split_once("\"::\"")
        .and_then(|(_, path)| path.strip_suffix('"'))
        .unwrap_or(name)
}

/// The issues the checks find in `facts`, under the lists of `rules`, without those about a [`Subject`] in `allowed`:
/// [`assess_near`] with no line of the files besides the added ones.
///
/// The order is fixed: protected files, changed tests, edited `RED:` tests, missing tests, markers; within a rule, the
/// order of the facts, and for the markers the file, then the kind.
#[must_use]
pub fn assess(rules: &Checks, facts: &RoundFacts, allowed: &[Subject]) -> Vec<Issue> {
    assess_near(rules, facts, &[], allowed)
}

/// The issues the checks find in `facts` and `unchanged`, the lines near the added ones that the round left as they
/// were, in the same files and in the order of their numbers; the rest as in [`assess`].
#[must_use]
pub fn assess_near(rules: &Checks, facts: &RoundFacts, unchanged: &[UnchangedLine], allowed: &[Subject]) -> Vec<Issue> {
    assess_pushed(rules, facts, unchanged, allowed, None)
}

/// [`assess_near`] for a round whose head `pushed` is on `origin`: the commits up to it are pushed, so the `RED:` commit
/// that comes after them clears them (the rule of `code_before_red`, private to this module). `None` when nothing of
/// the round is pushed.
#[must_use]
pub fn assess_pushed(
    rules: &Checks,
    facts: &RoundFacts,
    unchanged: &[UnchangedLine],
    allowed: &[Subject],
    pushed: Option<&CommitId>,
) -> Vec<Issue> {
    let mut issues = protected_changes(rules, facts);
    issues.extend(changed_tests(rules, facts));
    issues.extend(edited_red_tests(rules, facts));
    issues.extend(missing_tests(rules, facts));
    issues.extend(code_before_red(rules, facts, pushed));
    issues.extend(markers_added(rules, facts, unchanged));
    issues.retain(|issue| !allowed.contains(&issue.subject()));
    issues
}

/// The issues for the tests `removed` that the merge base listed and the tip no longer does, in order: one issue for
/// each name, the cause the census adds beside [`Issue::TestChanged`]. The caller judges, allows and groups them as any
/// other issue, so a round with a removed test is sent back exactly as a round that changed an existing test.
#[must_use]
pub fn removed_test_issues(removed: &[String]) -> Vec<Issue> {
    removed
        .iter()
        .map(|name| Issue::RemovedTest { name: name.clone() })
        .collect()
}

/// The protected paths `file` touches: where it was when it moved out of one and where it is when it is in one, each
/// once, so that an allowance for one end does not cover the other.
fn protected_paths<'a>(rules: &Checks, file: &'a FileChange) -> Vec<&'a RepoPath> {
    let old = match &file.change {
        Change::Renamed { from } => Some(from),
        Change::Added | Change::Modified | Change::Deleted => None,
    };
    old.into_iter()
        .chain(std::iter::once(&file.path))
        .filter(|path| rules.protected_paths.matches(path))
        .collect()
}

/// The protected files the round changed.
fn protected_changes(rules: &Checks, facts: &RoundFacts) -> Vec<Issue> {
    facts
        .files
        .iter()
        .flat_map(|file| {
            let change = match file.change {
                Change::Added => Touch::Added,
                Change::Modified => Touch::Modified,
                Change::Deleted => Touch::Deleted,
                Change::Renamed { .. } => Touch::Renamed,
            };
            protected_paths(rules, file)
                .into_iter()
                .map(move |path| Issue::ProtectedChanged {
                    path: path.clone(),
                    change,
                })
        })
        .collect()
}

/// The existing test files the round changed other than by added lines; a protected file is the first rule's.
fn changed_tests(rules: &Checks, facts: &RoundFacts) -> Vec<Issue> {
    facts
        .files
        .iter()
        .filter(|file| protected_paths(rules, file).is_empty())
        .filter_map(|file| {
            let mode_changed = facts.mode_changed.contains(&file.path);
            let (existing, how) = match (&file.change, file.lines) {
                (Change::Added, _) => return None,
                (Change::Modified, Lines::Text { added: 1.., removed: 0 }) if !mode_changed => return None,
                (Change::Deleted, _) => (&file.path, TestChange::Deleted),
                (Change::Renamed { from }, _) => (from, TestChange::Renamed { to: file.path.clone() }),
                (Change::Modified, Lines::Binary) => (&file.path, TestChange::EditedBinary),
                // Lines only added, or none: what else changed is the mode. Git lists a file as modified with no line
                // changed when only its mode changed.
                (Change::Modified, Lines::Text { removed: 0, .. }) => (&file.path, TestChange::ModeChanged),
                (Change::Modified, Lines::Text { removed, .. }) => (&file.path, TestChange::Edited { removed }),
            };
            rules.test_paths.matches(existing).then(|| Issue::TestChanged {
                path: existing.clone(),
                how,
            })
        })
        .collect()
}

/// The test files a `RED:` commit touched that a later commit took lines out of, unless that commit is a `TEST-FIX:`
/// of test files that the description names.
fn edited_red_tests(rules: &Checks, facts: &RoundFacts) -> Vec<Issue> {
    let mut issues = Vec::new();
    let mut reported: HashSet<(&RepoPath, &CommitId)> = HashSet::new();
    for (position, red) in facts
        .commits
        .iter()
        .enumerate()
        .filter(|(_, commit)| commit.subject.starts_with(RED_PREFIX))
    {
        let tests: Vec<&RepoPath> = red
            .files
            .iter()
            .map(|file| &file.path)
            .filter(|path| rules.test_paths.matches(path))
            .collect();
        if tests.is_empty() {
            continue;
        }
        let later = later_commits(&facts.commits, position);
        let having_red: HashSet<&CommitId> = std::iter::once(&red.id)
            .chain(later.iter().map(|commit| &commit.id))
            .collect();
        for edit in later {
            if is_named_test_fix(rules, facts, edit) {
                continue;
            }
            for file in changes_after(edit, &having_red).filter(|file| {
                file.takes_lines_out()
                    && (edit.parents.len() < 2 || facts.files.iter().any(|changed| changed.path == file.path))
            }) {
                if tests.contains(&&file.path) && reported.insert((&file.path, &edit.id)) {
                    issues.push(Issue::RedTestEdited {
                        path: file.path.clone(),
                        red: red.id.clone(),
                        edit: edit.id.clone(),
                    });
                }
            }
        }
    }
    issues
}

/// A merge's resolution-owned lines, regardless of which parent carries RED. Unread resolution facts retain the
/// first-parent fallback: other-parent diffs can describe incoming work or an ours merge's discarded branch.
fn changes_after<'a>(commit: &'a CommitFacts, having: &HashSet<&CommitId>) -> impl Iterator<Item = &'a FileChange> {
    let files = if commit.parents.len() > 1 {
        commit.merge_own.as_deref().unwrap_or_else(|| {
            commit
                .parents
                .first()
                .filter(|parent| having.contains(parent))
                .and_then(|_| commit.merge_files.first())
                .map_or(&[][..], Vec::as_slice)
        })
    } else {
        &commit.files
    };
    files.iter()
}

/// The commits that come after the one at `position` in its history, in the order of `commits`: those that have it or
/// another of them as a parent.
fn later_commits(commits: &[CommitFacts], position: usize) -> Vec<&CommitFacts> {
    let Some((first, after)) = commits.get(position..).and_then(<[CommitFacts]>::split_first) else {
        return Vec::new();
    };
    let mut ancestors: HashSet<&CommitId> = HashSet::from([&first.id]);
    let mut later = Vec::new();
    for commit in after {
        if commit.parents.iter().any(|parent| ancestors.contains(parent)) {
            ancestors.insert(&commit.id);
            later.push(commit);
        }
    }
    later
}

/// Whether `commit` is a `TEST-FIX:` that touches test files only and that the description names.
fn is_named_test_fix(rules: &Checks, facts: &RoundFacts, commit: &CommitFacts) -> bool {
    commit.subject.starts_with(TEST_FIX_PREFIX)
        && !commit.files.is_empty()
        && commit.files.iter().all(|file| rules.test_paths.matches(&file.path))
        && names_commit(&facts.description, &commit.id)
}

/// Whether the section of `description` that is headed `## Tests changed after RED` names `commit`, by its ID or by
/// an abbreviation of at least seven digits.
fn names_commit(description: &str, commit: &CommitId) -> bool {
    let mut inside = false;
    for line in description.lines() {
        let line = line.trim();
        if line.starts_with('#') {
            inside = line.trim_end_matches(':').eq_ignore_ascii_case(TEST_FIX_HEADING);
        } else if inside
            && line
                .split(|c: char| !c.is_ascii_alphanumeric())
                .any(|word| word.len() >= MIN_ABBREVIATION && commit.as_str().starts_with(&word.to_ascii_lowercase()))
        {
            return true;
        }
    }
    false
}

/// Whether `path` is production code: a path of the code list that is not a test.
fn is_production(rules: &Checks, path: &RepoPath) -> bool {
    rules.code_paths.matches(path) && !rules.test_paths.matches(path)
}

/// Whether the round, as a whole, changes production code: a file of it is production code or was renamed out of it.
fn round_changes_code(rules: &Checks, facts: &RoundFacts) -> bool {
    facts.files.iter().any(|file| {
        is_production(rules, &file.path)
            || matches!(&file.change, Change::Renamed { from } if is_production(rules, from))
    })
}

/// `NoTests` when the round changes production code, adds no line to a test file or inline Rust test module, and has
/// no commit that says why.
fn missing_tests(rules: &Checks, facts: &RoundFacts) -> Option<Issue> {
    let adds_tests = !facts.inline_tests.is_empty()
        || facts
            .files
            .iter()
            .any(|file| rules.test_paths.matches(&file.path) && file.puts_lines_in());
    let excused = says_test_first_not_possible(facts);
    (round_changes_code(rules, facts) && !adds_tests && !excused).then_some(Issue::NoTests)
}

/// Whether `commit` is a `RED:` commit: its subject says so and it puts lines into a test file or an inline Rust test
/// module.
fn is_red(rules: &Checks, facts: &RoundFacts, commit: &CommitFacts) -> bool {
    commit.subject.starts_with(RED_PREFIX)
        && (commit
            .files
            .iter()
            .any(|file| rules.test_paths.matches(&file.path) && file.puts_lines_in())
            || facts.inline_tests.iter().any(|inline| inline.commit == commit.id))
}

/// Whether `commit` changes production code: it has one parent, so that a merge is judged by the commits it brings, and
/// one of its files is production code.
fn changes_code(rules: &Checks, commit: &CommitFacts) -> bool {
    commit.parents.len() == 1 && commit.files.iter().any(|file| is_production(rules, &file.path))
}

/// Whether a commit of the round says why its test could not come first.
fn says_test_first_not_possible(facts: &RoundFacts) -> bool {
    facts
        .commits
        .iter()
        .any(|commit| says_no_test_first(&commit.subject) || says_no_test_first(&commit.body))
}

/// `CodeBeforeRed` when a commit that changes production code is not a `RED:` commit and has no `RED:` commit among
/// its ancestors in the round (TDD-1): the first such commit, oldest first. A round that `NoTests` already holds back, or
/// that a commit excuses with `Test-First: not possible`, is not judged again; nor is one whose diff has no production
/// code.
///
/// Code that is pushed (the commits up to `pushed`, the head of the round's branch on `origin`) is not judged when a
/// `RED:` commit of the round comes after it: rewriting pushed history is refused, so the fix is a commit added after
/// the code.
///
/// The ancestors are followed through every parent, so that the commits of a member branch merged into a lead's branch
/// are judged by their own history and not by their place in the list.
fn code_before_red(rules: &Checks, facts: &RoundFacts, pushed: Option<&CommitId>) -> Option<Issue> {
    // A round whose diff leaves production code as it was has no code to judge, whatever its commits did on the way.
    if !round_changes_code(rules, facts) || missing_tests(rules, facts).is_some() || says_test_first_not_possible(facts)
    {
        return None;
    }
    let reds: Vec<&CommitFacts> = facts
        .commits
        .iter()
        .filter(|commit| is_red(rules, facts, commit))
        .collect();
    let covered_by_red = ancestors_of(facts, &red_parents(&reds));
    let pushed_commits = ancestors_of(facts, &pushed.into_iter().collect::<Vec<_>>());
    // The commits that are red or come after one, in the order of `facts.commits`, in which a commit follows its parents.
    let mut after_red: HashSet<&CommitId> = HashSet::new();
    for commit in &facts.commits {
        let red = is_red(rules, facts, commit);
        let follows_red = commit.parents.iter().any(|parent| after_red.contains(parent));
        let excused = pushed_commits.contains(&commit.id) && covered_by_red.contains(&commit.id);
        if !red && !follows_red && changes_code(rules, commit) && !excused {
            return Some(Issue::CodeBeforeRed {
                commit: commit.id.clone(),
            });
        }
        if red || follows_red {
            after_red.insert(&commit.id);
        }
    }
    None
}

/// The parents of the `RED:` commits `reds`: the commits from which the ancestors that a `RED:` commit covers start.
fn red_parents<'a>(reds: &[&'a CommitFacts]) -> Vec<&'a CommitId> {
    reds.iter().flat_map(|commit| commit.parents.iter()).collect()
}

/// The commits of the round that `starts` are or come after, following every parent through the commits of `facts`:
/// a commit that is not in the round ends the walk.
fn ancestors_of<'a>(facts: &'a RoundFacts, starts: &[&'a CommitId]) -> HashSet<&'a CommitId> {
    let by_id: BTreeMap<&CommitId, &CommitFacts> = facts.commits.iter().map(|commit| (&commit.id, commit)).collect();
    let mut seen: HashSet<&CommitId> = HashSet::new();
    let mut stack: Vec<&CommitId> = starts.to_vec();
    while let Some(id) = stack.pop() {
        if !seen.insert(id) {
            continue;
        }
        if let Some(commit) = by_id.get(id) {
            stack.extend(commit.parents.iter());
        }
    }
    seen
}

/// Whether a line of `message` is `Test-First: not possible`, a dash and a reason.
fn says_no_test_first(message: &str) -> bool {
    message.lines().any(|line| {
        line.trim()
            .strip_prefix(TEST_FIRST_NOT_POSSIBLE)
            .and_then(|rest| rest.trim_start().strip_prefix(REASON_DASHES))
            .is_some_and(|reason| !reason.trim().is_empty())
    })
}

/// Whether `description` names the file `path` with its whole path: where it occurs, a delimiter or the edge of the text
/// comes right before it, and after it come a delimiter or the edge of the text, with dots, question marks and bangs of
/// a sentence between. Naming `crates/other/src/a.rs`, `src/a.rs.orig` or `src/a.rs@backup` does not name `src/a.rs`.
fn names_path(description: &str, path: &RepoPath) -> bool {
    let path = path.as_str();
    // `get` finds no text only off a character boundary, which `match_indices` never gives: such a place names nothing.
    description.match_indices(path).any(|(start, _)| {
        let starts = description
            .get(..start)
            .is_some_and(|before| before.chars().next_back().is_none_or(is_delimiter));
        let ends = description
            .get(start..)
            .and_then(|from| from.strip_prefix(path))
            .is_some_and(|after| {
                after
                    .trim_start_matches(SENTENCE_MARKS)
                    .chars()
                    .next()
                    .is_none_or(is_delimiter)
            });
        starts && ends
    })
}

/// The characters that end a sentence and may follow a path in it.
const SENTENCE_MARKS: [char; 3] = ['.', '?', '!'];

/// The ASCII punctuation that ends a path in a description: markdown's quotes, brackets, emphasis, anchors and cells, and
/// prose's commas, semicolons and colons.
const DELIMITERS: &str = "`\"'()[]{}<>,;:#=*|";

/// Whether `c` ends the text of a path in a description: white space, punctuation outside ASCII (`«…»`) or one of
/// [`DELIMITERS`]. Every other character may be part of a file name, so that a longer name is no mention of a shorter.
fn is_delimiter(c: char) -> bool {
    c.is_whitespace() || (!c.is_alphanumeric() && !c.is_ascii_punctuation()) || DELIMITERS.contains(c)
}

/// The name of a build script: Cargo runs it at build time, so the round's code in it is judged with the rights of the daemon.
const BUILD_SCRIPT: &str = "build.rs";

/// Whether a marker of the file `path` is an issue: a test may not ask whether it runs under test, which only production
/// code may do; a test or a build script may not end its process; a build script and the other markers hold anywhere.
fn marker_applies(rules: &Checks, path: &RepoPath, marker: markers::Marker) -> bool {
    match marker {
        markers::Marker::ChecksUnderTest => is_production(rules, path),
        markers::Marker::ExitsTheProcess => rules.test_paths.matches(path) || path.file_name() == BUILD_SCRIPT,
        markers::Marker::SkipsTest
        | markers::Marker::SuppressesLint
        | markers::Marker::HidesTests
        | markers::Marker::BuildScript => true,
    }
}

/// The added lines that have a marker — and the attributes wrapped over lines that have one and an added line, as far as
/// `unchanged` shows them —, one issue for each file and kind, in a file the description does not name.
fn markers_added(rules: &Checks, facts: &RoundFacts, unchanged: &[UnchangedLine]) -> Vec<Issue> {
    let mut found: BTreeMap<(&RepoPath, markers::Marker), (u32, u32)> = BTreeMap::new();
    // The lines of a file follow each other in the facts; a wrapped attribute is read over the lines of one file.
    for lines in facts.added.chunk_by(|one, next| one.path == next.path) {
        let Some(path) = lines.first().map(|line| &line.path) else {
            continue;
        };
        let Some(extension) = path.extension() else {
            continue;
        };
        if names_path(&facts.description, path) {
            continue;
        }
        let mut numbered: Vec<markers::Line<'_>> = lines
            .iter()
            .map(|line| markers::Line {
                number: line.number,
                text: line.text.as_str(),
                added: true,
            })
            .chain(
                unchanged
                    .iter()
                    .filter(|line| line.path == *path)
                    .map(|line| markers::Line {
                        number: line.number,
                        text: line.text.as_str(),
                        added: false,
                    }),
            )
            .collect();
        numbered.sort_by_key(|line| line.number);
        for (number, marker) in markers::markers_touching(extension, &numbered) {
            if !marker_applies(rules, path, marker) {
                continue;
            }
            let (first, count) = found.entry((path, marker)).or_insert((number, 0));
            *first = (*first).min(number);
            *count = count.saturating_add(1);
        }
    }
    // A build script is judged as a file: a round that changes it has an issue even when none of its lines was added.
    for file in &facts.files {
        if file.path.file_name() != BUILD_SCRIPT
            || file.change == Change::Deleted
            || names_path(&facts.description, &file.path)
        {
            continue;
        }
        let (_, count) = found
            .entry((&file.path, markers::Marker::BuildScript))
            .or_insert((1, 0));
        *count = count.saturating_add(1);
    }
    found
        .into_iter()
        .map(|((path, marker), (line, count))| Issue::Marker {
            path: path.clone(),
            marker,
            line,
            count,
        })
        .collect()
}

#[cfg(test)]
mod tests;
