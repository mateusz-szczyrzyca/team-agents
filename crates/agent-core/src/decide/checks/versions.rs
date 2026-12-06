//! The version rule of the checks before a review: a round that changes the code of a versioned directory raises that
//! directory's version by one minor, and a round that raises it changes something.
//!
//! Which directories are versioned comes from the repository's `versioned_dirs` list; a directory is a versioned crate
//! when its `Cargo.toml` has a `version = "X.Y.Z"` line in its `[package]` table. The daemon reads the versions with git;
//! the rule here decides from them.

use std::fmt;

use super::{Change, FileChange, Issue, Lines};
use crate::config::Checks;
use crate::repo_path::{PathPatterns, RepoPath};

/// The file of a versioned directory that holds its version.
pub const MANIFEST: &str = "Cargo.toml";

/// A version `major.minor.patch` of a versioned directory.
/// Versions compare by major, then minor, then patch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CrateVersion {
    /// The first number: a round never changes it.
    pub major: u64,
    /// The second number: a round that changes code raises it by one.
    pub minor: u64,
    /// The third number: a round that raises the minor sets it to 0.
    pub patch: u64,
}

impl fmt::Display for CrateVersion {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

impl CrateVersion {
    /// Whether the minor has a next number; at the largest one no version is a valid raise, so the rule must not take
    /// the unchanged version for one.
    #[must_use]
    pub fn can_be_raised(&self) -> bool {
        self.minor.checked_add(1).is_some()
    }

    /// The version a round that changes the code must give the directory: minor + 1, patch 0.
    #[must_use]
    pub fn raised(&self) -> Self {
        Self {
            major: self.major,
            minor: self.minor.saturating_add(1),
            patch: 0,
        }
    }
}

/// The version of the `[package]` that `manifest`, the text of a `Cargo.toml`, declares in a line `version = "X.Y.Z"`;
/// none when it has no such line (a workspace member that inherits its version, or no `[package]`).
#[must_use]
pub fn package_version(manifest: &str) -> Option<CrateVersion> {
    let mut in_package = false;
    for line in manifest.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_package = without_comment(line) == "[package]";
        } else if in_package {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            if key.trim() == "version" {
                return quoted_version(value);
            }
        }
    }
    None
}

/// The line without a trailing comment and the blanks before it.
fn without_comment(line: &str) -> &str {
    line.split_once('#').map_or(line, |(code, _)| code).trim()
}

/// The version that `value`, what follows `version =`, spells as a string `"X.Y.Z"`; none for anything else.
fn quoted_version(value: &str) -> Option<CrateVersion> {
    let text = without_comment(value).strip_prefix('"')?.strip_suffix('"')?;
    let mut numbers = text.split('.').map(number);
    let version = CrateVersion {
        major: numbers.next()??,
        minor: numbers.next()??,
        patch: numbers.next()??,
    };
    numbers.next().is_none().then_some(version)
}

/// The number that `part` spells with digits only.
fn number(part: &str) -> Option<u64> {
    if part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    part.parse().ok()
}

/// The versions of one directory before and after a round.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirVersions {
    /// The directory.
    pub dir: RepoPath,
    /// Its version at the merge base; none when it was not a versioned crate there.
    pub base: Option<CrateVersion>,
    /// Its version at the head; none when it is not a versioned crate there.
    pub head: Option<CrateVersion>,
}

/// The version of one directory at the tip of the target branch: when the target branch raised it after the round left
/// it, the round raises it from there, so that its version is not one the target branch already has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetVersion {
    /// The directory.
    pub dir: RepoPath,
    /// Its version at the tip of the target branch; none when it is not a versioned crate there.
    pub version: Option<CrateVersion>,
}

/// The directories of `versioned` that contain a file `files` changes (where a file moved from too): the ones whose
/// versions are to be read.
#[must_use]
pub fn version_candidates(versioned: &PathPatterns, files: &[FileChange]) -> Vec<RepoPath> {
    let mut found: Vec<RepoPath> = Vec::new();
    for path in files.iter().flat_map(touched_paths) {
        for dir in path.directories() {
            if versioned.matches(&dir) && !found.contains(&dir) {
                found.push(dir);
            }
        }
    }
    found
}

/// The paths a change touches: where the file is, and where it was when it moved.
fn touched_paths(file: &FileChange) -> impl Iterator<Item = &RepoPath> {
    let from = match &file.change {
        Change::Renamed { from } => Some(from),
        Change::Added | Change::Modified | Change::Deleted => None,
    };
    std::iter::once(&file.path).chain(from)
}

/// Whether `path` is a file of `dir`, at any depth.
fn is_inside(dir: &RepoPath, path: &RepoPath) -> bool {
    path.directories().contains(dir)
}

/// The issues of the version rule in a round that changes `files` and whose directories have `versions`: for each
/// directory of `versioned` with a version at the merge base and at the head, `VersionNotRaised` when the round changes a file of it that is neither a test (by the `test_paths` of
/// `rules`) nor its `Cargo.toml` and the version is not the base's raised, and `VersionRaisedWithoutChange` when the
/// version differs and the round changes nothing else there but tests. An empty `versioned` finds nothing.
#[must_use]
pub fn version_issues(
    versioned: &PathPatterns,
    rules: &Checks,
    files: &[FileChange],
    versions: &[DirVersions],
) -> Vec<Issue> {
    version_issues_against_target(versioned, rules, files, versions, &[])
}

/// [`version_issues`], with the versions the directories have at the tip of the target branch in `target`: a round whose
/// merge base is behind a raise on the target branch raises from the target branch's version, the newer of the two.
#[must_use]
pub fn version_issues_against_target(
    versioned: &PathPatterns,
    rules: &Checks,
    files: &[FileChange],
    versions: &[DirVersions],
    target: &[TargetVersion],
) -> Vec<Issue> {
    versions
        .iter()
        .filter(|found| versioned.matches(&found.dir))
        .filter_map(|found| {
            let (base, head) = found.base.zip(found.head)?;
            let code_changed = changes_code(rules, files, &found.dir);
            let from = target
                .iter()
                .find(|tip| tip.dir == found.dir)
                .and_then(|tip| tip.version)
                .map_or(base, |tip| tip.max(base));
            if code_changed && (!from.can_be_raised() || head != from.raised()) {
                Some(Issue::VersionNotRaised {
                    dir: found.dir.clone(),
                    base: from,
                    head,
                })
            } else if !code_changed && head != base {
                Some(Issue::VersionRaisedWithoutChange { dir: found.dir.clone() })
            } else {
                None
            }
        })
        .collect()
}

/// Whether `file` is a modified `Cargo.toml` of a versioned directory in `versions` whose diff changes exactly one
/// line (one added, one removed) and whose directory version differs between base and head.
#[must_use]
pub fn version_only_manifest_change(file: &FileChange, versions: &[DirVersions]) -> bool {
    if !matches!(
        (&file.change, file.lines),
        (Change::Modified, Lines::Text { added: 1, removed: 1 })
    ) {
        return false;
    }
    let Some(dir) = file
        .path
        .as_str()
        .strip_suffix(MANIFEST)
        .and_then(|prefix| prefix.strip_suffix('/'))
    else {
        return false;
    };
    versions.iter().any(|found| {
        found.dir.as_str() == dir && matches!((found.base, found.head), (Some(base), Some(head)) if base != head)
    })
}

/// The directories of `versioned` whose code `files` change: the crates a release raises. A directory whose only changes
/// are tests or its own manifest is not among them.
#[must_use]
pub fn code_changed_dirs(rules: &Checks, versioned: &PathPatterns, files: &[FileChange]) -> Vec<RepoPath> {
    version_candidates(versioned, files)
        .into_iter()
        .filter(|dir| changes_code(rules, files, dir))
        .collect()
}

/// Whether the round changes a file of `dir` that is neither a test nor the directory's own manifest.
pub(super) fn changes_code(rules: &Checks, files: &[FileChange], dir: &RepoPath) -> bool {
    files.iter().flat_map(touched_paths).any(|path| {
        is_inside(dir, path) && !rules.test_paths.matches(path) && path.as_str() != format!("{dir}/{MANIFEST}")
    })
}

#[cfg(test)]
mod tests {}
