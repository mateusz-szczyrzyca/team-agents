//! Pull request size under the developer rules, independent of the checkout.
use super::{Git, GitError, GitOperation, Reach, Revision, arg, text};
use agent_core::config::default_size_exclude;
use agent_core::repo_path::{PathPattern, PathPatterns, RepoPath};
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
    ///
    /// # Errors
    /// Returns the errors of the bounded git diff command, including [`GitError::NotARepoPath`]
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
        let exclusions = size_exclude.as_slice().iter().map(exclude_pathspec).collect::<Vec<_>>();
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
            arg("."),
        ];
        for exclusion in &exclusions {
            args.push(arg(exclusion));
        }
        let captured = self.run_ok(operation, Reach::Local, &args).await?;
        let patch = text(operation, &captured.stdout)?;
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
                    excluded = tests.matches(&file) || size_exclude.matches(&file);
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
}

/// Translates a path pattern into a git glob pathspec that excludes the paths the pattern matches.
fn exclude_pathspec(pattern: &PathPattern) -> String {
    let text = pattern.as_str();
    let glob = if text.ends_with('/') {
        format!("{text}**")
    } else if text.contains('/') {
        text.to_owned()
    } else {
        format!("**/{text}")
    };
    format!(":(glob,exclude){glob}")
}
