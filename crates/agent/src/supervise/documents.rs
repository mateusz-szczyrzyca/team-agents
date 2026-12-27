//! Lists the human's supervision documents for `wake.md` and tracks their content hashes across runs.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};

use agent_core::config::RepoName;
use agent_core::repo_path::RepoPath;
use rustix::fs::{Mode, OFlags, open, openat};
use rustix::io::Errno;
use serde::{Deserialize, Serialize};

use super::model::{ModelError, RunLayout};

/// Files larger than this are listed with a warning in `wake.md`.
const MAX_DOCUMENT_BYTES: u64 = 256 * 1024;
/// Bytes of a document hashed for the changed mark; must match [`MAX_DOCUMENT_BYTES`].
const HASH_LIMIT_BYTES: usize = 256 * 1024;
/// Longest line searched for a Markdown heading; longer lines are not headings.
const MAX_HEADING_LINE_BYTES: usize = 64 * 1024;
/// FNV-1a offset basis of the 64-bit content hash.
const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
/// FNV-1a prime of the 64-bit content hash.
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;
/// Name of the file under the supervisor's state volume holding the document hashes and problem list.
const STATE_FILE: &str = "document-hashes.json";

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

/// One document listed in `wake.md`.
#[derive(Debug)]
struct DocumentEntry {
    /// Stable identity across runs, used for the stored content hash and problem set.
    key: String,
    /// Path shown to the model in `wake.md`.
    display: String,
    /// Directory the document must stay inside.
    base: PathBuf,
    /// Path of the document relative to `base`.
    relative: String,
}

/// What reading one document found.
#[derive(Debug)]
struct DocumentInfo {
    /// Hex FNV-1a hash of the document's first 256 KiB and its size.
    hash: String,
    /// First Markdown heading, or `(no heading)` when there is none.
    heading: String,
    /// Size of the document in bytes.
    size: u64,
}

/// The result of opening and reading one listed document.
#[derive(Debug)]
enum DocumentRead {
    /// The document does not exist.
    Missing,
    /// The document is a directory, a symlink or another non-regular file.
    NotRegular,
    /// The document exists but cannot be read.
    Unreadable(io::Error),
    /// The document was read.
    Found(DocumentInfo),
}

/// Content hashes and problem documents remembered between runs.
#[derive(Debug, Default, Serialize, Deserialize)]
struct DocumentState {
    /// Last content hash of each present document, by key.
    #[serde(default)]
    hashes: BTreeMap<String, String>,
    /// Documents that were missing or unreadable at the last run, so each problem is logged once.
    #[serde(default)]
    missing: BTreeSet<String>,
}

/// The rendered document section of `wake.md` and the state to save after `wake.md` is written.
#[derive(Debug)]
pub(crate) struct RenderedDocuments {
    /// Markdown section listing the documents.
    pub(crate) text: String,
    /// Path of the document hash state file.
    state_path: PathBuf,
    /// Content hashes and problem documents for the next run.
    state: DocumentState,
}

impl RenderedDocuments {
    /// Writes the document hash state after `wake.md` was written successfully.
    ///
    /// # Errors
    /// [`ModelError`] when the state file cannot be serialized or replaced.
    pub(crate) fn save_state(self) -> Result<(), ModelError> {
        save_state(&self.state_path, &self.state)
    }
}

/// Renders the document section of `wake.md` and computes the state to save once it is written.
///
/// # Errors
/// [`ModelError`] when the documents directory or the stored hash state cannot be read.
pub(crate) fn render_documents(layout: &RunLayout) -> Result<RenderedDocuments, ModelError> {
    let entries = collect_entries(layout)?;
    let state_path = document_state_path(layout);
    let previous = load_state(&state_path)?;
    let mut state = DocumentState::default();
    let mut lines = Vec::with_capacity(entries.len());
    for entry in &entries {
        match read_document(&entry.base, &entry.relative) {
            DocumentRead::Missing => {
                log_problem_once(&previous, entry, "missing", None);
                state.missing.insert(entry.key.clone());
                lines.push(format!("- `{}` — missing", entry.display));
            }
            DocumentRead::NotRegular => {
                log_problem_once(&previous, entry, "not a regular file", None);
                state.missing.insert(entry.key.clone());
                lines.push(format!("- `{}` — not a regular file", entry.display));
            }
            DocumentRead::Unreadable(source) => {
                log_problem_once(&previous, entry, "unreadable", Some(&source));
                state.missing.insert(entry.key.clone());
                lines.push(format!("- `{}` — unreadable", entry.display));
            }
            DocumentRead::Found(info) => {
                let changed = previous.hashes.get(&entry.key) != Some(&info.hash);
                let mut line = format!("- `{}` — {} — {} bytes", entry.display, info.heading, info.size);
                if info.size > MAX_DOCUMENT_BYTES {
                    line.push_str(" — warning: larger than 256 KiB");
                }
                if changed {
                    line.push_str(" — changed");
                }
                lines.push(line);
                state.hashes.insert(entry.key.clone(), info.hash);
            }
        }
    }
    let mut text = String::from("## Documents\n\n");
    if lines.is_empty() {
        text.push_str("No documents.\n");
    } else {
        for line in lines {
            text.push_str(&line);
            text.push('\n');
        }
    }
    Ok(RenderedDocuments {
        text,
        state_path,
        state,
    })
}

/// Logs a missing or unreadable document once per key across runs.
fn log_problem_once(previous: &DocumentState, entry: &DocumentEntry, label: &str, source: Option<&io::Error>) {
    if previous.missing.contains(&entry.key) {
        return;
    }
    if let Some(source) = source {
        tracing::warn!(document = %entry.display, reason = label, error = %source, "supervisor document cannot be read");
    } else if label == "missing" {
        tracing::warn!(document = %entry.display, "supervisor document is missing");
    } else {
        tracing::warn!(document = %entry.display, reason = label, "supervisor document cannot be read");
    }
}

/// Collects the shared, supervisor-specific and project documents in display order.
fn collect_entries(layout: &RunLayout) -> Result<Vec<DocumentEntry>, ModelError> {
    let mut entries = Vec::new();
    let mut seen = BTreeSet::new();
    for name in list_shared_documents(&layout.documents_dir)? {
        let display = format!("documents/{name}");
        if seen.insert(display.clone()) {
            entries.push(DocumentEntry {
                key: display.clone(),
                display,
                base: layout.documents_dir.clone(),
                relative: name,
            });
        }
    }
    for relative in &layout.supervisor_documents {
        let display = format!("documents/{}", relative.as_str());
        if seen.insert(display.clone()) {
            entries.push(DocumentEntry {
                key: display.clone(),
                display,
                base: layout.documents_dir.clone(),
                relative: relative.as_str().to_owned(),
            });
        }
    }
    for project in &layout.project_documents {
        for relative in &project.documents {
            let key = format!("repo:{}:{}", project.repo.as_str(), relative.as_str());
            if !seen.insert(key.clone()) {
                continue;
            }
            let path = project.clone_dir.join(relative.as_str());
            let display = path.display().to_string();
            entries.push(DocumentEntry {
                key,
                display,
                base: project.clone_dir.clone(),
                relative: relative.as_str().to_owned(),
            });
        }
    }
    Ok(entries)
}

/// Lists the `*.md` files of `directory` with `goals.md` first when it exists.
fn list_shared_documents(directory: &Path) -> Result<Vec<String>, ModelError> {
    let listing = match fs::read_dir(directory) {
        Ok(listing) => listing,
        Err(source) if source.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(source) => return Err(ModelError::Io("read documents dir", directory.to_path_buf(), source)),
    };
    let mut names = Vec::new();
    for entry in listing {
        let entry = entry.map_err(|source| ModelError::Io("read documents dir", directory.to_path_buf(), source))?;
        let path = entry.path();
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if path.extension().and_then(|extension| extension.to_str()) == Some("md") {
            names.push(name);
        }
    }
    names.sort();
    if let Some(position) = names.iter().position(|name| name == "goals.md") {
        let goals = names.remove(position);
        names.insert(0, goals);
    }
    Ok(names)
}

/// Opens `relative` inside `base` without following any symbolic link.
fn open_confined(base: &Path, relative: &str) -> Result<File, DocumentRead> {
    let directory_flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
    let mut directory = match open(base, directory_flags, Mode::empty()) {
        Ok(directory) => directory,
        Err(errno) if errno == Errno::NOENT => return Err(DocumentRead::Missing),
        Err(errno) if errno == Errno::NOTDIR || errno == Errno::LOOP => return Err(DocumentRead::NotRegular),
        Err(errno) => return Err(DocumentRead::Unreadable(io::Error::from(errno))),
    };
    let mut components = Path::new(relative).components().peekable();
    while let Some(component) = components.next() {
        let Component::Normal(name) = component else {
            return Err(DocumentRead::NotRegular);
        };
        if components.peek().is_some() {
            directory = match openat(&directory, name, directory_flags | OFlags::NOFOLLOW, Mode::empty()) {
                Ok(next) => next,
                Err(errno) if errno == Errno::NOENT => return Err(DocumentRead::Missing),
                Err(errno) if errno == Errno::NOTDIR || errno == Errno::LOOP => {
                    return Err(DocumentRead::NotRegular);
                }
                Err(errno) => return Err(DocumentRead::Unreadable(io::Error::from(errno))),
            };
        } else {
            let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
            return match openat(&directory, name, flags, Mode::empty()) {
                Ok(fd) => Ok(File::from(fd)),
                Err(errno) if errno == Errno::NOENT => Err(DocumentRead::Missing),
                Err(errno) if errno == Errno::LOOP || errno == Errno::NOTDIR || errno == Errno::ISDIR => {
                    Err(DocumentRead::NotRegular)
                }
                Err(errno) => Err(DocumentRead::Unreadable(io::Error::from(errno))),
            };
        }
    }
    Err(DocumentRead::NotRegular)
}

/// Reads one document's size, first heading and content hash without leaving its source directory.
fn read_document(base: &Path, relative: &str) -> DocumentRead {
    let mut file = match open_confined(base, relative) {
        Ok(file) => file,
        Err(read) => return read,
    };
    let metadata = match file.metadata() {
        Ok(metadata) => metadata,
        Err(source) => return DocumentRead::Unreadable(source),
    };
    if !metadata.file_type().is_file() {
        return DocumentRead::NotRegular;
    }
    let size = metadata.len();
    let mut hash = FNV_OFFSET;
    let mut hashed = 0_usize;
    let mut heading = None;
    let mut line = Vec::new();
    let mut line_overflow = false;
    let mut buffer = [0_u8; 8192];
    loop {
        let read = match file.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(source) if source.kind() == io::ErrorKind::Interrupted => continue,
            Err(source) => return DocumentRead::Unreadable(source),
        };
        let Some(chunk) = buffer.get(..read) else {
            return DocumentRead::Unreadable(io::Error::other("invalid read size"));
        };
        if hashed < HASH_LIMIT_BYTES {
            let take = HASH_LIMIT_BYTES.saturating_sub(hashed).min(chunk.len());
            for byte in chunk.iter().take(take) {
                hash ^= u64::from(*byte);
                hash = hash.wrapping_mul(FNV_PRIME);
            }
            hashed = hashed.saturating_add(take);
        }
        if heading.is_none() {
            for byte in chunk {
                if *byte == b'\n' {
                    if !line_overflow && let Some(found) = heading_in_line(&line) {
                        heading = Some(found);
                        break;
                    }
                    line.clear();
                    line_overflow = false;
                } else if line.len() < MAX_HEADING_LINE_BYTES {
                    line.push(*byte);
                } else {
                    line_overflow = true;
                }
            }
        }
        if heading.is_some() && hashed >= HASH_LIMIT_BYTES {
            break;
        }
    }
    if heading.is_none() && !line_overflow {
        heading = heading_in_line(&line);
    }
    for byte in size.to_le_bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    DocumentRead::Found(DocumentInfo {
        hash: format!("{hash:016x}"),
        heading: heading.unwrap_or_else(|| "(no heading)".to_owned()),
        size,
    })
}

/// Returns the first Markdown heading of one line, when it has one.
fn heading_in_line(line: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(line).ok()?;
    first_heading(text).map(str::to_owned)
}

/// Returns the first Markdown ATX heading of `text`, without its leading hashes.
fn first_heading(text: &str) -> Option<&str> {
    for line in text.lines() {
        let trimmed = line.trim_start();
        let after = trimmed.trim_start_matches('#');
        let hashes = trimmed.len() - after.len();
        if !(1..=6).contains(&hashes) {
            continue;
        }
        if !after.is_empty() && !after.starts_with([' ', '\t']) {
            continue;
        }
        let heading = after.trim().trim_end_matches('#').trim();
        if !heading.is_empty() {
            return Some(heading);
        }
    }
    None
}

/// The path of the document hash state in the supervisor's state volume.
fn document_state_path(layout: &RunLayout) -> PathBuf {
    layout.work_dir.parent().unwrap_or(&layout.work_dir).join(STATE_FILE)
}

/// Loads the stored document state; a missing file is an empty state.
fn load_state(path: &Path) -> Result<DocumentState, ModelError> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(source) if source.kind() == io::ErrorKind::NotFound => return Ok(DocumentState::default()),
        Err(source) => return Err(ModelError::Io("read document hashes", path.to_path_buf(), source)),
    };
    serde_json::from_str(&text).map_err(|source| ModelError::DocumentState {
        path: path.to_path_buf(),
        source,
    })
}

/// Writes the document state atomically into the supervisor's state volume.
fn save_state(path: &Path, state: &DocumentState) -> Result<(), ModelError> {
    let text = serde_json::to_string_pretty(state).map_err(|source| ModelError::DocumentState {
        path: path.to_path_buf(),
        source,
    })?;
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)
        .map_err(|source| ModelError::Io("create document hashes dir", parent.to_path_buf(), source))?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)
        .map_err(|source| ModelError::Io("create document hashes file", path.to_path_buf(), source))?;
    temporary
        .write_all(text.as_bytes())
        .map_err(|source| ModelError::Io("write document hashes", path.to_path_buf(), source))?;
    temporary
        .flush()
        .map_err(|source| ModelError::Io("flush document hashes", path.to_path_buf(), source))?;
    temporary
        .persist(path)
        .map_err(|error| ModelError::Io("replace document hashes", path.to_path_buf(), error.error))?;
    Ok(())
}
