//! Lists the human's supervision documents for `wake.md` and tracks their content hashes across runs.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use agent_core::config::RepoName;
use agent_core::repo_path::RepoPath;
use serde_json::{Map, Value};

use super::model::{ModelError, RunLayout};

/// Files larger than this are listed with a warning in `wake.md`.
const MAX_DOCUMENT_BYTES: u64 = 256 * 1024;
/// Bytes read from the start of a document to find its first heading.
const HEADING_BYTES: usize = 8192;
/// FNV-1a offset basis of the 64-bit content hash.
const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
/// FNV-1a prime of the 64-bit content hash.
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;
/// Name of the file under the supervisor's state volume holding the document hashes and missing list.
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
    /// Stable identity across runs, used for the stored content hash and missing set.
    key: String,
    /// Path shown to the model in `wake.md`.
    display: String,
    /// Filesystem path to read.
    path: PathBuf,
}

/// What reading one document found.
#[derive(Debug)]
struct DocumentInfo {
    /// Hex FNV-1a hash of the document's bytes.
    hash: String,
    /// First Markdown heading, or `(no heading)` when there is none.
    heading: String,
    /// Size of the document in bytes.
    size: u64,
}

/// Content hashes and missing documents remembered between runs.
#[derive(Debug, Default)]
struct DocumentState {
    /// Last content hash of each present document, by key.
    hashes: BTreeMap<String, String>,
    /// Documents that were missing at the last run, so each missing file is logged once.
    missing: BTreeSet<String>,
}

/// Renders the document section of `wake.md` and updates the stored content hashes.
///
/// # Errors
/// [`ModelError`] when a document or the stored hash state cannot be read or written.
pub(crate) fn render_documents(layout: &RunLayout) -> Result<String, ModelError> {
    let entries = collect_entries(layout)?;
    let state_path = document_state_path(layout);
    let previous = load_state(&state_path)?;
    let mut hashes = BTreeMap::new();
    let mut missing = BTreeSet::new();
    let mut lines = Vec::with_capacity(entries.len());
    for entry in &entries {
        let Some(info) = read_document(&entry.path)? else {
            if !previous.missing.contains(&entry.key) {
                tracing::warn!(document = %entry.display, "supervisor document is missing");
            }
            missing.insert(entry.key.clone());
            lines.push(format!("- `{}` — missing", entry.display));
            continue;
        };
        let changed = previous.hashes.get(&entry.key) != Some(&info.hash);
        let mut line = format!("- `{}` — {} — {} bytes", entry.display, info.heading, info.size);
        if info.size > MAX_DOCUMENT_BYTES {
            line.push_str(" — warning: larger than 256 KiB");
        }
        if changed {
            line.push_str(" — changed");
        }
        lines.push(line);
        hashes.insert(entry.key.clone(), info.hash);
    }
    save_state(&state_path, &hashes, &missing)?;
    let mut text = String::from("## Documents\n\n");
    if lines.is_empty() {
        text.push_str("No documents.\n");
    } else {
        for line in lines {
            text.push_str(&line);
            text.push('\n');
        }
    }
    Ok(text)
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
                path: layout.documents_dir.join(name),
            });
        }
    }
    for relative in &layout.supervisor_documents {
        let display = format!("documents/{}", relative.as_str());
        if seen.insert(display.clone()) {
            entries.push(DocumentEntry {
                key: display.clone(),
                display,
                path: layout.documents_dir.join(relative.as_str()),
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
            entries.push(DocumentEntry { key, display, path });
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
        if path.extension().and_then(|extension| extension.to_str()) == Some("md") && path.is_file() {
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

/// Reads one document's size, first heading and content hash; `None` when it does not exist.
fn read_document(path: &Path) -> Result<Option<DocumentInfo>, ModelError> {
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(source) if source.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => return Err(ModelError::Io("read document", path.to_path_buf(), source)),
    };
    let size = file
        .metadata()
        .map_err(|source| ModelError::Io("inspect document", path.to_path_buf(), source))?
        .len();
    let mut hash = FNV_OFFSET;
    let mut heading_bytes = Vec::with_capacity(HEADING_BYTES);
    let mut buffer = [0_u8; 8192];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|source| ModelError::Io("read document", path.to_path_buf(), source))?;
        if read == 0 {
            break;
        }
        let chunk = buffer.get(..read).ok_or_else(|| {
            ModelError::Io(
                "read document",
                path.to_path_buf(),
                io::Error::other("invalid read size"),
            )
        })?;
        for byte in chunk {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(FNV_PRIME);
            if heading_bytes.len() < HEADING_BYTES {
                heading_bytes.push(*byte);
            }
        }
    }
    let heading = heading_from_bytes(&heading_bytes);
    Ok(Some(DocumentInfo {
        hash: format!("{hash:016x}"),
        heading,
        size,
    }))
}

/// Returns the first Markdown heading of the document prefix, or `(no heading)` when there is none.
fn heading_from_bytes(bytes: &[u8]) -> String {
    let text = match std::str::from_utf8(bytes) {
        Ok(text) => text,
        Err(error) if error.error_len().is_none() => {
            let Some(prefix) = bytes
                .get(..error.valid_up_to())
                .and_then(|prefix| std::str::from_utf8(prefix).ok())
            else {
                return "(no heading)".to_owned();
            };
            prefix
        }
        Err(_) => return "(no heading)".to_owned(),
    };
    first_heading(text).unwrap_or("(no heading)").to_owned()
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
    let value: Value = serde_json::from_str(&text).map_err(|source| ModelError::DocumentState {
        path: path.to_path_buf(),
        source,
    })?;
    let object = value
        .as_object()
        .ok_or_else(|| invalid_state(path, "document hashes are not an object"))?;
    let mut state = DocumentState::default();
    if let Some(hashes) = object.get("hashes") {
        let hashes = hashes
            .as_object()
            .ok_or_else(|| invalid_state(path, "hashes is not an object"))?;
        for (key, hash) in hashes {
            let hash = hash
                .as_str()
                .ok_or_else(|| invalid_state(path, "a document hash is not a string"))?;
            state.hashes.insert(key.clone(), hash.to_owned());
        }
    }
    if let Some(missing) = object.get("missing") {
        let missing = missing
            .as_array()
            .ok_or_else(|| invalid_state(path, "missing is not an array"))?;
        for key in missing {
            let key = key
                .as_str()
                .ok_or_else(|| invalid_state(path, "a missing document key is not a string"))?;
            state.missing.insert(key.to_owned());
        }
    }
    Ok(state)
}

/// Builds a typed error for an invalid document hash state file.
fn invalid_state(path: &Path, message: &str) -> ModelError {
    ModelError::DocumentState {
        path: path.to_path_buf(),
        source: serde_json::Error::io(io::Error::new(io::ErrorKind::InvalidData, message.to_owned())),
    }
}

/// Writes the document state atomically into the supervisor's state volume.
fn save_state(path: &Path, hashes: &BTreeMap<String, String>, missing: &BTreeSet<String>) -> Result<(), ModelError> {
    let mut object = Map::new();
    let hash_object = hashes
        .iter()
        .map(|(key, hash)| (key.clone(), Value::String(hash.clone())))
        .collect::<Map<_, _>>();
    object.insert("hashes".to_owned(), Value::Object(hash_object));
    let missing_values = missing.iter().cloned().map(Value::String).collect::<Vec<_>>();
    object.insert("missing".to_owned(), Value::Array(missing_values));
    let text = serde_json::to_string_pretty(&Value::Object(object)).map_err(|source| ModelError::DocumentState {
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
