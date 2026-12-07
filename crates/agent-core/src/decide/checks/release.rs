//! Chooses legacy version checks or the opt-in harness-owned release checks.

use super::{Change, DirVersions, FileChange, Issue, TargetVersion, versions};
use crate::config::{Checks, Release};
use crate::repo_path::{PathPatterns, RepoPath};
use std::collections::{BTreeMap, BTreeSet};

/// The version-related facts of a round, independent of its release policy.
#[derive(Debug)]
pub struct VersionRound<'a> {
    /// Which crate directories are versioned.
    pub versioned: &'a PathPatterns,
    /// The repository's code and test classification.
    pub rules: &'a Checks,
    /// Paths changed by the round.
    pub files: &'a [FileChange],
    /// Crate versions at merge base and round head.
    pub versions: &'a [DirVersions],
    /// Crate versions at the target tip.
    pub target: &'a [TargetVersion],
}

/// A changed release file reconstructed at the two ends of the round's diff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseText {
    /// The repository-relative file name.
    pub path: RepoPath,
    /// Its text at the merge base; empty for a new file.
    pub base: String,
    /// Its text at the round head; empty for a deleted file.
    pub head: String,
}

/// Release policy and file contents, supplied only for per-item rounds.
#[derive(Debug)]
pub struct ReleaseRound<'a> {
    /// Required fragment, release history and ordered tags.
    pub settings: &'a Release,
    /// Contents of changed fragments, manifests and lock files.
    pub texts: &'a [ReleaseText],
}

/// The reserved release files among `texts` that a round changed: the fragment history, a workspace package version
/// line of a manifest in `dirs`, or a workspace version in `Cargo.lock`.
#[must_use]
pub fn reserved_release_issues(settings: &Release, dirs: &[RepoPath], texts: &[ReleaseText]) -> Vec<Issue> {
    texts
        .iter()
        .filter(|text| {
            let manifest = dirs.iter().any(|dir| text.path.as_str() == format!("{dir}/Cargo.toml"));
            text.path == settings.whatsnew
                || (manifest && package_version_lines(&text.base) != package_version_lines(&text.head))
                || (text.path.as_str() == "Cargo.lock"
                    && workspace_versions(&text.base) != workspace_versions(&text.head))
        })
        .map(|text| Issue::ReleaseFileTouched {
            path: text.path.clone(),
        })
        .collect()
}

/// Checks the fragment and reserved release files when opted in; otherwise applies the legacy version rule.
#[must_use]
pub fn version_or_release_issues(round: &VersionRound<'_>, release: Option<&ReleaseRound<'_>>) -> Vec<Issue> {
    let Some(release) = release else {
        return versions::version_issues_against_target(
            round.versioned,
            round.rules,
            round.files,
            round.versions,
            round.target,
        );
    };
    let dirs: Vec<_> = round
        .versions
        .iter()
        .filter(|v| round.versioned.matches(&v.dir))
        .collect();
    let changed: BTreeSet<_> = dirs
        .iter()
        .filter(|v| versions::changes_code(round.rules, round.files, &v.dir))
        .filter_map(|v| v.dir.as_str().rsplit('/').next().map(str::to_owned))
        .collect();
    let dir_paths: Vec<RepoPath> = dirs.iter().map(|v| v.dir.clone()).collect();
    let mut issues = reserved_release_issues(release.settings, &dir_paths, release.texts);
    let fragment = round
        .files
        .iter()
        .any(|file| file.path == release.settings.fragment && !matches!(file.change, Change::Deleted));
    let text = release.texts.iter().find(|text| text.path == release.settings.fragment);
    if !fragment || text.is_none() {
        if !changed.is_empty() {
            issues.push(Issue::ReleaseFragmentMissing {
                fragment: release.settings.fragment.clone(),
                whatsnew: release.settings.whatsnew.clone(),
            });
        }
        return issues;
    }
    if changed.is_empty() {
        // No merge can release a branch that changes no versioned crate's code (the release commit has no crate to
        // raise), so the fragment is removed whatever it says, even when it does not parse.
        issues.push(Issue::ReleaseFragmentWithoutCode {
            fragment: release.settings.fragment.clone(),
        });
        return issues;
    }
    if let Some(text) = text {
        match crate::fragment::parse_fragment(&text.head, &release.settings.tags) {
            Err(crate::fragment::FragmentError::Invalid { line, reason }) => {
                issues.push(Issue::ReleaseFragmentInvalid {
                    fragment: release.settings.fragment.clone(),
                    line,
                    reason,
                });
            }
            Ok(fragment) => {
                let tags = fragment.tags();
                let missing: Vec<_> = changed.difference(&tags).cloned().collect();
                let extra: Vec<_> = tags.difference(&changed).cloned().collect();
                if !missing.is_empty() || !extra.is_empty() {
                    issues.push(Issue::ReleaseFragmentTags {
                        fragment: release.settings.fragment.clone(),
                        missing,
                        extra,
                    });
                }
            }
        }
    }
    issues
}

/// The literal version assignments in the package table, including their formatting.
fn package_version_lines(text: &str) -> Vec<&str> {
    let mut package = false;
    text.lines()
        .filter(|line| {
            let trimmed = line.trim();
            if trimmed.starts_with('[') {
                // A table header may carry a comment: `[package] # the crate` is still the package table.
                package = trimmed
                    .split('#')
                    .next()
                    .is_some_and(|header| header.trim_end() == "[package]");
            }
            package && assignment(trimmed, "version").is_some()
        })
        .collect()
}

/// Reads an assignment without interpreting its value, so malformed edits remain observable.
fn assignment<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let (name, value) = line.split_once('=')?;
    (name.trim() == key).then(|| value.trim())
}

/// Workspace package versions only; registry and git packages keep their own release policy.
fn workspace_versions(text: &str) -> BTreeMap<&str, Vec<&str>> {
    text.split("[[package]]")
        .skip(1)
        .filter_map(|package| {
            let lines: Vec<_> = package.lines().collect();
            if lines.iter().any(|line| assignment(line, "source").is_some()) {
                return None;
            }
            let name = lines
                .iter()
                .find_map(|line| assignment(line, "name"))?
                .trim_matches('"');
            Some((
                name,
                lines
                    .into_iter()
                    .filter(|line| assignment(line, "version").is_some())
                    .collect(),
            ))
        })
        .collect()
}

#[cfg(test)]
mod tests;
