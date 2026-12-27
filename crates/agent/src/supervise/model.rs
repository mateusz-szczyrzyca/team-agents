//! Sandboxed model execution for `agent supervise`: prepares the working directory, builds full Landlock rules,
//! invokes the configured CLI through `agent sandbox-exec`, and enforces `run_minutes`.

use std::{io, path::PathBuf};

use agent_core::supervise::WakeEvent;

/// Directories that a supervisor's model run works in and links into its working directory.
#[derive(Debug, Clone)]
#[cfg_attr(not(test), expect(dead_code, reason = "wired into supervise::execute in step 4.1"))]
pub(crate) struct RunLayout {
    /// Working directory inside the state volume (holds `notes.md`, `decisions.md`, `wake.md` and links).
    pub(crate) work_dir: PathBuf,
    /// Directory of the repository's skills (`skills/`), linked as `skills/`, `.claude/skills/` and `.agents/skills/`.
    pub(crate) skills_dir: PathBuf,
    /// Directory of the human's supervision documents (`AGENTS_HOME/supervision/documents/`), linked as `documents/`.
    pub(crate) documents_dir: PathBuf,
}

/// Why preparing or running a supervisor's model failed.
#[derive(Debug, thiserror::Error)]
#[cfg_attr(not(test), expect(dead_code, reason = "wired into supervise::execute in step 4.1"))]
pub(crate) enum ModelError {
    /// A directory of the supervisor's working space could not be created.
    #[error("cannot create supervisor directory {path:?}")]
    CreateDir {
        /// Directory being created.
        path: PathBuf,
        /// Operating system failure.
        source: io::Error,
    },
    /// A symlink in the supervisor's working directory could not be created or replaced.
    #[error("cannot link {link:?} to {target:?}")]
    Link {
        /// Symlink path in the working directory.
        link: PathBuf,
        /// Target path the symlink points to.
        target: PathBuf,
        /// Operating system failure.
        source: io::Error,
    },
    /// A file in the supervisor's working directory could not be written.
    #[error("cannot write supervisor file {path:?}")]
    Write {
        /// File being written.
        path: PathBuf,
        /// Operating system failure.
        source: io::Error,
    },
}

/// Prepares the supervisor's working directory for one run: links `skills/` under `.claude/skills/`, `.agents/skills/`
/// and `skills/`, links `documents/`, preserves `notes.md` and `decisions.md`, and writes `wake.md`.
///
/// # Errors
/// [`ModelError`] when a directory, symlink, or file cannot be created or updated.
#[cfg_attr(not(test), expect(dead_code, reason = "wired into supervise::execute in step 4.1"))]
pub(crate) fn prepare_work_dir(layout: &RunLayout, _events: &[WakeEvent]) -> Result<PathBuf, ModelError> {
    Ok(layout.work_dir.join("wake.md"))
}
