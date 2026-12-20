//! Pull request size under the developer rules, independent of the checkout.
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::string::FromUtf8Error;

use super::{Git, GitError, GitOperation, Reach, Revision, arg, diagnostic, text, whole};
use agent_core::config::default_size_exclude;
use agent_core::repo_path::{InvalidRepoPath, PathPatterns, RepoPath};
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
    /// including `R100`, because git's similarity score ignores line order.
    ///
    /// A changed-path name that is not UTF-8 is matched for exclusions after lossy decoding, so patterns with a
    /// valid prefix or wildcard (`tests/**`, `*`) still cover it; invalid bytes become U+FFFD. An excluded name is
    /// skipped, while an included single path or destination that is unparseable is an error rather than a silent
    /// undercount. A rename or copy from an unparseable source to a valid included destination is counted by
    /// passing both raw pathspecs to git, with `core.quotePath` on so its patch header is valid UTF-8.
    ///
    /// # Errors
    /// Returns the errors of the bounded git commands, [`GitError::NotUtf8`] or [`GitError::NotARepoPath`] when an
    /// included change has an unparseable path, and [`GitError::NotARepoPath`] when a patch header does not name a
    /// valid repository path.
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
        let mut raw_sources = BTreeSet::new();
        for entry in parse_changed_paths(operation, whole(operation, &named.stdout, self.limits)?)? {
            match entry {
                ChangedPath::Single(path) => match path {
                    PathToken::Repo(path) => {
                        if !is_excluded(&path, tests, size_exclude) {
                            paths.insert(path);
                        }
                    }
                    PathToken::Unparseable(path) => {
                        if !path.is_excluded(tests, size_exclude) {
                            return Err(path.into_error(operation));
                        }
                    }
                },
                ChangedPath::Rename { from, to } | ChangedPath::Copy { from, to } => {
                    let to = match to {
                        PathToken::Repo(path) => path,
                        PathToken::Unparseable(path) => {
                            if path.is_excluded(tests, size_exclude) {
                                continue;
                            }
                            return Err(path.into_error(operation));
                        }
                    };
                    if is_excluded(&to, tests, size_exclude) {
                        continue;
                    }
                    match from {
                        PathToken::Repo(from) => {
                            paths.insert(from);
                        }
                        PathToken::Unparseable(from) => {
                            raw_sources.insert(from.bytes().to_vec());
                        }
                    }
                    // Git reports R100 for reordered lines, so the patch decides whether lines changed.
                    paths.insert(to);
                }
            }
        }
        if paths.is_empty() {
            return Ok(0);
        }
        let mut literals = paths
            .iter()
            .map(|path| OsString::from(format!(":(literal){}", path.as_str())))
            .collect::<Vec<_>>();
        for bytes in &raw_sources {
            let mut literal = b":(literal)".to_vec();
            literal.extend_from_slice(bytes);
            literals.push(OsString::from_vec(literal));
        }
        let mut args = vec![
            arg("-c"),
            arg("core.quotePath=true"),
            arg("diff"),
            arg("-U100000"),
            arg("--no-ext-diff"),
            arg("--no-textconv"),
            arg("-M"),
            arg(&range),
            arg("--"),
        ];
        for literal in &literals {
            args.push(literal.as_os_str());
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
            if let Some(file) = patch_header_path(operation, line)? {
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
    Single(PathToken),
    /// A rename from `from` to `to`.
    Rename {
        /// The path before the rename.
        from: PathToken,
        /// The path after the rename.
        to: PathToken,
    },
    /// A copy from `from` to `to`.
    Copy {
        /// The copied source path.
        from: PathToken,
        /// The new copy path.
        to: PathToken,
    },
}

/// A path token of `git diff --name-status -z`: a valid [`RepoPath`] or why it is not one.
enum PathToken {
    /// A valid repository path.
    Repo(RepoPath),
    /// A path git printed that cannot be represented as a [`RepoPath`].
    Unparseable(UnparseablePath),
}

/// Why a path token is not a [`RepoPath`].
enum UnparseablePath {
    /// The token is not UTF-8.
    NotUtf8(FromUtf8Error),
    /// The token is valid UTF-8 but not a repository path.
    NotRepoPath(InvalidRepoPath),
}

impl PathToken {
    /// Parses one NUL-separated path token from git.
    fn parse(bytes: &[u8]) -> Self {
        match String::from_utf8(bytes.to_vec()) {
            Ok(text) => match RepoPath::try_from(text) {
                Ok(path) => Self::Repo(path),
                Err(source) => Self::Unparseable(UnparseablePath::NotRepoPath(source)),
            },
            Err(source) => Self::Unparseable(UnparseablePath::NotUtf8(source)),
        }
    }
}

impl UnparseablePath {
    /// The raw path bytes git printed.
    fn bytes(&self) -> &[u8] {
        match self {
            Self::NotUtf8(source) => source.as_bytes(),
            Self::NotRepoPath(source) => source.value.as_bytes(),
        }
    }

    /// Whether the path is excluded, matching its lossy UTF-8 form against the patterns.
    ///
    /// Invalid bytes become U+FFFD, so a pattern with a valid prefix or wildcard (`tests/**`, `*`) still covers
    /// the name; a name that cannot be parsed even after lossy decoding is not excluded.
    fn is_excluded(&self, tests: &PathPatterns, size_exclude: &PathPatterns) -> bool {
        let Ok(path) = RepoPath::try_from(String::from_utf8_lossy(self.bytes()).into_owned()) else {
            return false;
        };
        is_excluded(&path, tests, size_exclude)
    }

    /// The error returned when an included change with this path cannot be counted safely.
    fn into_error(self, operation: GitOperation) -> GitError {
        match self {
            Self::NotUtf8(source) => GitError::NotUtf8 { operation, source },
            Self::NotRepoPath(source) => GitError::NotARepoPath { operation, source },
        }
    }
}

/// Whether `path` is excluded by the configured test paths or size-exclude patterns.
fn is_excluded(path: &RepoPath, tests: &PathPatterns, size_exclude: &PathPatterns) -> bool {
    tests.matches(path) || size_exclude.matches(path)
}

/// The repository path named by a `--- ` or `+++ ` patch header, when it has one.
///
/// Git quotes paths with non-ASCII bytes, quotes, backslashes or control characters under
/// `core.quotePath=true`; the body of a quoted path is decoded byte by byte. A header path that is not a valid
/// [`RepoPath`] is ignored: included destinations were validated before diffing, so only a rename or copy source
/// can be unparseable, and the destination decides whether the change is excluded.
fn patch_header_path(operation: GitOperation, line: &str) -> Result<Option<RepoPath>, GitError> {
    let (rest, prefix) = if let Some(rest) = line.strip_prefix("--- ") {
        (rest, "a/")
    } else if let Some(rest) = line.strip_prefix("+++ ") {
        (rest, "b/")
    } else {
        return Ok(None);
    };
    let rest = rest.strip_suffix('\t').unwrap_or(rest);
    let bytes = if let Some(quoted) = rest.strip_prefix('"') {
        let Some(body) = quoted.strip_suffix('"') else {
            return Err(GitError::Unexpected {
                operation,
                output: diagnostic(line.as_bytes()),
            });
        };
        unquote_git_path(operation, body, line)?
    } else {
        rest.as_bytes().to_vec()
    };
    let Ok(text) = String::from_utf8(bytes) else {
        return Ok(None);
    };
    let Some(path) = text.strip_prefix(prefix) else {
        return Ok(None);
    };
    match RepoPath::try_from(path.to_owned()) {
        Ok(path) => Ok(Some(path)),
        Err(_) => Ok(None),
    }
}

/// Decodes the body of a C-style quoted Git path, without its surrounding quotes.
fn unquote_git_path(operation: GitOperation, body: &str, line: &str) -> Result<Vec<u8>, GitError> {
    let unexpected = || GitError::Unexpected {
        operation,
        output: diagnostic(line.as_bytes()),
    };
    let mut bytes = Vec::with_capacity(body.len());
    let mut rest = body.as_bytes();
    while let Some((&first, tail)) = rest.split_first() {
        if first != b'\\' {
            bytes.push(first);
            rest = tail;
            continue;
        }
        let Some((&escaped, tail)) = tail.split_first() else {
            return Err(unexpected());
        };
        rest = tail;
        match escaped {
            b'a' => bytes.push(0x07),
            b'b' => bytes.push(0x08),
            b't' => bytes.push(b'\t'),
            b'n' => bytes.push(b'\n'),
            b'v' => bytes.push(0x0b),
            b'f' => bytes.push(0x0c),
            b'r' => bytes.push(b'\r'),
            b'\\' => bytes.push(b'\\'),
            b'"' => bytes.push(b'"'),
            b'0'..=b'7' => {
                let mut value = u16::from(escaped - b'0');
                for _ in 0..2 {
                    let Some((&digit, tail)) = rest.split_first() else {
                        return Err(unexpected());
                    };
                    if !(b'0'..=b'7').contains(&digit) {
                        return Err(unexpected());
                    }
                    rest = tail;
                    value = value.saturating_mul(8).saturating_add(u16::from(digit - b'0'));
                }
                let Ok(byte) = u8::try_from(value) else {
                    return Err(unexpected());
                };
                bytes.push(byte);
            }
            _ => return Err(unexpected()),
        }
    }
    Ok(bytes)
}

/// Reads the NUL-separated output of `git diff --name-status -M -z`.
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
                ChangedPath::Single(PathToken::parse(path))
            }
            Some((b'R', score)) if score.iter().all(u8::is_ascii_digit) => {
                let from = tokens.next().ok_or_else(unexpected)?;
                let to = tokens.next().ok_or_else(unexpected)?;
                ChangedPath::Rename {
                    from: PathToken::parse(from),
                    to: PathToken::parse(to),
                }
            }
            Some((b'C', score)) if score.iter().all(u8::is_ascii_digit) => {
                let from = tokens.next().ok_or_else(unexpected)?;
                let to = tokens.next().ok_or_else(unexpected)?;
                ChangedPath::Copy {
                    from: PathToken::parse(from),
                    to: PathToken::parse(to),
                }
            }
            _ => return Err(unexpected()),
        };
        entries.push(entry);
    }
    Ok(entries)
}
