//! Collects release-policy inputs without changing the legacy git path.

use agent_core::config::{PublicationMode, Release};
use agent_core::decide::checks::{FileChange, release::ReleaseText};
use agent_core::repo_path::{PathPatterns, RepoPath};
use agent_core::state::CommitId;
use agent_runtime::git::{Git, GitError, Revision};

/// The release table applies only to per-item teams.
pub(super) fn policy(release: Option<&Release>, publication: PublicationMode) -> Option<&Release> {
    match publication {
        PublicationMode::PerItem => release,
        PublicationMode::Integration => None,
    }
}

/// Reads the changed release files and all versioned crate directories at either end of the diff.
///
/// # Errors
/// Returns [`GitError`] when a tree or file cannot be read, decoded or represented as a repository path.
pub(super) async fn inputs(
    git: &Git,
    base: &CommitId,
    head: &CommitId,
    settings: &Release,
    files: &[FileChange],
    versioned: &PathPatterns,
) -> Result<(Vec<RepoPath>, Vec<ReleaseText>), GitError> {
    let mut dirs = std::collections::BTreeSet::new();
    for commit in [base, head] {
        for blob in git.tree_blobs(commit).await? {
            if let Some(dir) = blob.strip_suffix("/Cargo.toml") {
                let dir = RepoPath::try_from(dir.to_owned()).map_err(|source| GitError::NotARepoPath {
                    operation: agent_runtime::git::GitOperation::LsTree,
                    source,
                })?;
                if versioned.matches(&dir) {
                    dirs.insert(dir);
                }
            }
        }
    }
    let paths: std::collections::BTreeSet<_> = files
        .iter()
        .flat_map(|file| {
            let from = match &file.change {
                agent_core::decide::checks::Change::Renamed { from } => Some(from),
                agent_core::decide::checks::Change::Added
                | agent_core::decide::checks::Change::Modified
                | agent_core::decide::checks::Change::Deleted => None,
            };
            std::iter::once(&file.path).chain(from)
        })
        .filter(|path| {
            **path == settings.fragment
                || **path == settings.whatsnew
                || path.as_str() == "Cargo.lock"
                || path
                    .as_str()
                    .strip_suffix("/Cargo.toml")
                    .is_some_and(|dir| dirs.iter().any(|found| found.as_str() == dir))
        })
        .cloned()
        .collect();
    let mut texts = Vec::new();
    for path in paths {
        texts.push(ReleaseText {
            base: text_at(git, base, &path).await?,
            head: text_at(git, head, &path).await?,
            path,
        });
    }
    Ok((dirs.into_iter().collect(), texts))
}

/// A missing file has empty text; all other read failures remain errors.
async fn text_at(git: &Git, commit: &CommitId, path: &RepoPath) -> Result<String, GitError> {
    match git.file_at(&Revision::Commit(commit.clone()), path).await? {
        Some(text) => Ok(text),
        None => Ok(String::new()),
    }
}

#[cfg(test)]
mod tests;
