//! Collects release-policy inputs without changing the legacy git path.

use agent_core::config::{PublicationMode, Release};
use agent_core::decide::checks::{FileChange, release::ReleaseText};
use agent_core::repo_path::{PathPatterns, RepoPath};
use agent_core::state::CommitId;
use agent_runtime::git::{Git, GitError};

/// The release table applies only to per-item teams.
pub(super) fn policy(release: Option<&Release>, publication: PublicationMode) -> Option<&Release> {
    match publication {
        PublicationMode::PerItem => release,
        PublicationMode::Integration => None,
    }
}

/// Reads the changed release files and all versioned crate directories at either end of the diff.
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
            base: text_at_end(git, head, base, &path).await?,
            head: text_at_end(git, base, head, &path).await?,
            path,
        });
    }
    Ok((dirs.into_iter().collect(), texts))
}

/// Reassembles the whole text from numbered added and unchanged diff lines.
async fn text_at_end(git: &Git, base: &CommitId, head: &CommitId, path: &RepoPath) -> Result<String, GitError> {
    let paths = std::slice::from_ref(path);
    let mut lines: std::collections::BTreeMap<_, _> = git
        .range_added_lines(base, head, paths)
        .await?
        .into_iter()
        .map(|line| (line.number, line.text))
        .collect();
    lines.extend(
        git.range_unchanged_lines(base, head, paths)
            .await?
            .into_iter()
            .map(|line| (line.number, line.text)),
    );
    let mut text = String::new();
    for line in lines.into_values() {
        text.push_str(&line);
        text.push('\n');
    }
    Ok(text)
}

#[cfg(test)]
mod tests;
