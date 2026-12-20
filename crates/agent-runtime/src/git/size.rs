//! Pull request size under the developer rules, independent of the checkout.
use std::collections::BTreeSet;

use super::{Git, GitError, GitOperation, Reach, Revision, arg, diagnostic, text, whole};
use agent_core::config::default_size_exclude;
use agent_core::repo_path::{PathPatterns, RepoPath};
use agent_core::state::CommitId;
impl Git {
    /// Counts added and deleted lines outside tests using the PR-1 diff and exclusions.
    ///
    /// # Errors
    /// Returns the errors of [`Self::pull_request_size_excluding`].
    pub async fn pull_request_size(&self, base: &Revision, head: &CommitId) -> Result<usize, GitError> {
        self.pull_request_size_excluding(base, head, &PathPatterns::default())
            .await
    }

    /// Counts a pull request while excluding the configured test paths as well as PR-1 defaults.
    /// Uses the destination path for a changed file and the original path for a deleted file.
    ///
    /// # Errors
    /// Returns the errors of [`Self::pull_request_size_with_exclusions`].
    pub async fn pull_request_size_excluding(
        &self,
        base: &Revision,
        head: &CommitId,
        tests: &PathPatterns,
    ) -> Result<usize, GitError> {
        let size_exclude = default_size_exclude();
        self.pull_request_size_with_exclusions(base, head, tests, &size_exclude)
            .await
    }

    /// Counts a pull request while excluding the configured test paths and size-exclude paths.
    /// Uses the destination path for a changed file and the original path for a deleted file.
    /// Changed paths and renames are discovered first, filtered with `PathPattern` semantics, and only the
    /// remaining paths are diffed, so excluded files never reach the patch output. Every rename is diffed,
    /// including `R100`, because git's similarity score ignores line order. Changed-path names that are not
    /// UTF-8 or not repository paths are skipped, so an excluded file with such a name does not fail the count.
    ///
    /// # Errors
    /// Returns the errors of the bounded git commands, including [`GitError::NotARepoPath`]
    /// when a patch header does not name a valid repository path.
    pub async fn pull_request_size_with_exclusions(
        &self,
        base: &Revision,
        head: &CommitId,
        tests: &PathPatterns,
        size_exclude: &PathPatterns,
    ) -> Result<usize, GitError> {
        let range = format!("{base}...{head}");
        let operation = GitOperation::Diff;
        let names_args = [
            arg("-c"),
            arg("core.quotePath=false"),
            arg("diff"),
            arg("--name-status"),
            arg("-M"),
            arg("-z"),
            arg(&range),
            arg("--"),
            arg("."),
        ];
        let named = self.run_ok(operation, Reach::Local, &names_args).await?;
        let mut paths = BTreeSet::new();
        for entry in parse_changed_paths(operation, whole(operation, &named.stdout, self.limits)?)? {
            match entry {
                ChangedPath::Single(path) => {
                    if !is_excluded(&path, tests, size_exclude) {
                        paths.insert(path);
                    }
                }
                ChangedPath::Rename { from, to } => {
                    if is_excluded(&to, tests, size_exclude) {
                        continue;
                    }
                    // Git reports R100 for reordered lines, so the patch decides whether lines changed.
                    paths.insert(from);
                    paths.insert(to);
                }
                ChangedPath::Copy { from, to } => {
                    if is_excluded(&to, tests, size_exclude) {
                        continue;
                    }
                    paths.insert(from);
                    paths.insert(to);
                }
            }
        }
        if paths.is_empty() {
            return Ok(0);
        }
        let mut args = vec![
            arg("-c"),
            arg("core.quotePath=false"),
            arg("diff"),
            arg("-U100000"),
            arg("--no-ext-diff"),
            arg("--no-textconv"),
            arg("-M"),
            arg(&range),
            arg("--"),
        ];
        let literals = paths
            .iter()
            .map(|path| format!(":(literal){}", path.as_str()))
            .collect::<Vec<_>>();
        for literal in &literals {
            args.push(arg(literal));
        }
        let captured = self.run_ok(operation, Reach::Local, &args).await?;
        let patch = text(operation, &captured.stdout)?;
        count_patch_lines(operation, &patch, tests, size_exclude)
    }
}

/// Counts added and deleted lines in `patch`, skipping excluded files and inline test modules.
fn count_patch_lines(
    operation: GitOperation,
    patch: &str,
    tests: &PathPatterns,
    size_exclude: &PathPatterns,
) -> Result<usize, GitError> {
    let mut header = true;
    let mut test = false;
    let mut armed = false;
    let mut excluded = false;
    let mut count = 0usize;
    for line in patch.lines() {
        if line.starts_with("diff --git ") {
            header = true;
            excluded = false;
            test = false;
            armed = false;
            continue;
        }
        if header {
            // The old path remains selected for deletion, whose new path is /dev/null.
            if let Some(file) = line.strip_prefix("--- a/").or_else(|| line.strip_prefix("+++ b/")) {
                let file = RepoPath::try_from(file.strip_suffix('\t').unwrap_or(file).to_owned())
                    .map_err(|source| GitError::NotARepoPath { operation, source })?;
                excluded = is_excluded(&file, tests, size_exclude);
            }
            if line.starts_with("@@") {
                header = false;
            }
            continue;
        }
        if excluded {
            continue;
        }
        let source = line.get(1..).unwrap_or_default();
        if !test && source.starts_with("#[cfg(test)]") {
            armed = true;
            continue;
        }
        if !test && armed && !source.is_empty() && !source.starts_with([' ', '#', ')']) {
            let declaration = source
                .strip_prefix("pub ")
                .or_else(|| source.strip_prefix("pub(crate) "))
                .unwrap_or(source);
            if declaration.starts_with("mod ") && declaration.contains('{') {
                test = true;
            }
            armed = false;
        }
        if !test && !armed && line.starts_with(['+', '-']) {
            count = count.saturating_add(1);
        }
    }
    Ok(count)
}

/// One entry of `git diff --name-status -M -z`.
enum ChangedPath {
    /// An added, modified, type-changed, deleted or otherwise single-path change.
    Single(RepoPath),
    /// A rename from `from` to `to`.
    Rename {
        /// The path before the rename.
        from: RepoPath,
        /// The path after the rename.
        to: RepoPath,
    },
    /// A copy from `from` to `to`.
    Copy {
        /// The copied source path.
        from: RepoPath,
        /// The new copy path.
        to: RepoPath,
    },
}

/// Whether `path` is excluded by the configured test paths or size-exclude patterns.
fn is_excluded(path: &RepoPath, tests: &PathPatterns, size_exclude: &PathPatterns) -> bool {
    tests.matches(path) || size_exclude.matches(path)
}

/// Reads the NUL-separated output of `git diff --name-status -M -z`, skipping entries whose paths are not
/// valid UTF-8 repository paths.
fn parse_changed_paths(operation: GitOperation, bytes: &[u8]) -> Result<Vec<ChangedPath>, GitError> {
    let mut tokens = bytes.split(|byte| *byte == 0).filter(|token| !token.is_empty());
    let mut entries = Vec::new();
    while let Some(status) = tokens.next() {
        let unexpected = || GitError::Unexpected {
            operation,
            output: diagnostic(status),
        };
        let entry = match status.split_first() {
            Some((b'A' | b'M' | b'T' | b'D' | b'U' | b'X' | b'B', [])) => {
                let path = tokens.next().ok_or_else(unexpected)?;
                changed_path(path).map(ChangedPath::Single)
            }
            Some((b'R', score)) if score.iter().all(u8::is_ascii_digit) => {
                let from = tokens.next().ok_or_else(unexpected)?;
                let to = tokens.next().ok_or_else(unexpected)?;
                match (changed_path(from), changed_path(to)) {
                    (Some(from), Some(to)) => Some(ChangedPath::Rename { from, to }),
                    _ => None,
                }
            }
            Some((b'C', score)) if score.iter().all(u8::is_ascii_digit) => {
                let from = tokens.next().ok_or_else(unexpected)?;
                let to = tokens.next().ok_or_else(unexpected)?;
                match (changed_path(from), changed_path(to)) {
                    (Some(from), Some(to)) => Some(ChangedPath::Copy { from, to }),
                    _ => None,
                }
            }
            _ => return Err(unexpected()),
        };
        if let Some(entry) = entry {
            entries.push(entry);
        }
    }
    Ok(entries)
}

/// A path token of `git diff --name-status -z` as a [`RepoPath`], or `None` when git printed a name that is
/// not UTF-8 or not a repository path.
///
/// Such a name cannot match a UTF-8 `PathPattern`; skipping it keeps an excluded file with such a name from
/// failing the count. The `a_non_utf8_file_name_is_skipped` test pins that choice.
fn changed_path(bytes: &[u8]) -> Option<RepoPath> {
    // Git prints file names as bytes; a non-UTF-8 name cannot be a RepoPath or match a UTF-8 PathPattern.
    let Ok(text) = String::from_utf8(bytes.to_vec()) else {
        return None;
    };
    RepoPath::try_from(text).ok()
}
