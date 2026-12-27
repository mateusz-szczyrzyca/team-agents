//! Sandboxed model execution for `agent supervise`: prepares the working directory, builds full Landlock rules,
//! invokes the configured CLI through `agent sandbox-exec`, and enforces `run_minutes`.

use std::{
    fs::{self, OpenOptions},
    io,
    os::unix::fs::symlink,
    path::{Path, PathBuf},
};

use agent_core::supervise::WakeEvent;

/// The file in the supervisor's working directory that holds this run's wake events.
const WAKE_FILE: &str = "wake.md";
/// The persistent supervisor files kept across runs.
const PERSISTENT_FILES: [&str; 2] = ["notes.md", "decisions.md"];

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
pub(crate) fn prepare_work_dir(layout: &RunLayout, events: &[WakeEvent]) -> Result<PathBuf, ModelError> {
    create_dir(&layout.work_dir)?;
    for rel in ["skills", ".claude/skills", ".agents/skills"] {
        replace_symlink(&layout.work_dir.join(rel), &layout.skills_dir)?;
    }
    replace_symlink(&layout.work_dir.join("documents"), &layout.documents_dir)?;
    for name in PERSISTENT_FILES {
        ensure_file(&layout.work_dir.join(name))?;
    }
    let wake_path = layout.work_dir.join(WAKE_FILE);
    fs::write(&wake_path, render_wake_file(events)).map_err(|source| ModelError::Write {
        path: wake_path.clone(),
        source,
    })?;
    Ok(wake_path)
}

/// Creates `path` and its parents.
fn create_dir(path: &Path) -> Result<(), ModelError> {
    fs::create_dir_all(path).map_err(|source| ModelError::CreateDir {
        path: path.to_path_buf(),
        source,
    })
}

/// Replaces any existing symlink at `link` with a symlink pointing to `target`, creating parent directories first.
fn replace_symlink(link: &Path, target: &Path) -> Result<(), ModelError> {
    if let Some(parent) = link.parent() {
        create_dir(parent)?;
    }
    match fs::symlink_metadata(link) {
        Ok(meta) if meta.file_type().is_symlink() => {
            fs::remove_file(link).map_err(|source| ModelError::Link {
                link: link.to_path_buf(),
                target: target.to_path_buf(),
                source,
            })?;
        }
        Ok(_) => {
            return Err(ModelError::Link {
                link: link.to_path_buf(),
                target: target.to_path_buf(),
                source: io::Error::new(io::ErrorKind::AlreadyExists, "existing entry is not a symlink"),
            });
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(source) => {
            return Err(ModelError::Link {
                link: link.to_path_buf(),
                target: target.to_path_buf(),
                source,
            });
        }
    }
    symlink(target, link).map_err(|source| ModelError::Link {
        link: link.to_path_buf(),
        target: target.to_path_buf(),
        source,
    })
}

/// Creates an empty file at `path` if absent, leaving existing contents untouched across runs.
fn ensure_file(path: &Path) -> Result<(), ModelError> {
    match OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(_file) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(source) => Err(ModelError::Write {
            path: path.to_path_buf(),
            source,
        }),
    }
}

/// Renders the wake events of one run as Markdown for `wake.md`.
fn render_wake_file(events: &[WakeEvent]) -> String {
    let mut out = String::from("# Wake events\n\n");
    for event in events {
        out.push_str("- ");
        out.push_str(event_label(*event));
        out.push('\n');
    }
    out
}

/// Human-readable label for one wake event in `wake.md`.
const fn event_label(event: WakeEvent) -> &'static str {
    match event {
        WakeEvent::Question => "question",
        WakeEvent::Notice => "notice",
        WakeEvent::Merge => "merge",
        WakeEvent::Stall => "stall",
        WakeEvent::DaemonSilent => "daemon_silent",
        WakeEvent::Tick => "tick",
    }
}
