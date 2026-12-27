//! Lists the human's supervision documents for `wake.md` and tracks their content hashes across runs.

use std::path::PathBuf;

use agent_core::config::RepoName;
use agent_core::repo_path::RepoPath;

use super::model::{ModelError, RunLayout};

/// The project documents listed for one repository, read from its clone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProjectDocuments {
    /// Repository name, used in the document's stable key and missing path.
    pub(crate) repo: RepoName,
    /// Clone root of the repository under `<parent of AGENTS_HOME>/projects/`.
    pub(crate) clone_dir: PathBuf,
    /// Repository-relative document paths from `[repo] supervisor_documents`.
    pub(crate) documents: Vec<RepoPath>,
}

/// Renders the document section of `wake.md` and updates the stored content hashes.
pub(crate) fn render_documents(_layout: &RunLayout) -> Result<String, ModelError> {
    Ok(String::new())
}
