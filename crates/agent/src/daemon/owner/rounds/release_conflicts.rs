//! Resolves only release-owned conflict hunks and verifies them after a restart.

use agent_core::decide::foreign_commits::BranchCommit;
use agent_core::release_conflict::{OwnedFile, resolve_owned_conflicts};
use agent_core::release_plan::is_owned_file;
use agent_core::repo_path::RepoPath;
use agent_runtime::git::{Git, Revision};
use agent_runtime::text_file::{read_text_file, replace_text_file};

use super::release_commit::{RELEASE_TEXT_BYTES, ReleaseError};
use super::{Lead, PublishError};
use crate::daemon::owner::Owner;

impl Owner {
    /// Plans every resolution before writing any file; a conflict outside owned hunks leaves the normal conflict path.
    ///
    /// # Errors
    /// [`PublishError::Git`] when unmerged paths cannot be read; [`PublishError::Release`] when
    /// a conflict text cannot be read or replaced.
    pub(super) async fn resolve_release_conflicts(
        &self,
        publisher: &Lead,
        git: &Git,
    ) -> Result<Option<Vec<RepoPath>>, PublishError> {
        let Some(repo) = self.release_repo(publisher) else {
            return Ok(None);
        };
        let paths = git.unmerged_paths().await?;
        if paths.is_empty() {
            return Ok(None);
        }
        let root = git.toplevel().await?;
        let mut edits = Vec::new();
        for path in &paths {
            let Some(kind) = owned_kind(repo, path) else {
                return Ok(None);
            };
            let target = root.as_path().join(path.as_str());
            let Some(file) =
                read_text_file(&target, RELEASE_TEXT_BYTES)
                    .await
                    .map_err(|source| ReleaseError::Read {
                        path: target.clone(),
                        source,
                    })?
            else {
                return Ok(None);
            };
            match resolve_owned_conflicts(kind, &file.text) {
                Ok(text) => edits.push((target, text, file.mode)),
                Err(reason) => {
                    // A non-owned or malformed hunk is the holder's to resolve, rather than a partial automatic merge.
                    agent_runtime::history::log_decision("release_conflict", &path.to_string(), &reason.to_string());
                    return Ok(None);
                }
            }
        }
        for (target, text, mode) in edits {
            replace_text_file(&target, &text, mode)
                .await
                .map_err(ReleaseError::from)?;
        }
        Ok(Some(paths))
    }

    /// Compares the committed merge to Git's reconstructed merge with exactly the permitted conflict edits applied.
    ///
    /// # Errors
    /// [`PublishError::Git`] when the merge cannot be reconstructed or its committed files cannot be read.
    pub(super) async fn release_merge_is_clean(
        &self,
        publisher: &Lead,
        git: &Git,
        merge: &BranchCommit,
    ) -> Result<bool, PublishError> {
        let Some(repo) = self.release_repo(publisher) else {
            return Ok(false);
        };
        let paths = git.merge_resolved_paths(merge).await?;
        if paths.is_empty() {
            return Ok(false);
        }
        for path in paths {
            let Some(kind) = owned_kind(repo, &path) else {
                return Ok(false);
            };
            let Some(automatic) = git.automatic_merge_file(merge, &path).await? else {
                return Ok(false);
            };
            let resolved = match resolve_owned_conflicts(kind, &automatic) {
                Ok(text) => text,
                // An arbitrary edit of an owned file is not proof of an approved conflict resolution.
                Err(reason) => {
                    agent_runtime::history::log_decision("release_merge_check", &path.to_string(), &reason.to_string());
                    return Ok(false);
                }
            };
            if git
                .file_at(&Revision::Commit(merge.commit.clone()), &path)
                .await?
                .as_ref()
                != Some(&resolved)
            {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

/// Classifies only files whose conflict hunks the harness can resolve, excluding the release fragment.
fn owned_kind(repo: &agent_core::config::RepoConfig, path: &RepoPath) -> Option<OwnedFile> {
    let release = repo.release.as_ref()?;
    if *path == release.whatsnew {
        Some(OwnedFile::WhatsNew)
    } else if path.as_str() == "Cargo.lock" {
        Some(OwnedFile::Lock)
    } else if *path != release.fragment && is_owned_file(release, &repo.versioned_dirs, path) {
        Some(OwnedFile::Manifest)
    } else {
        None
    }
}
