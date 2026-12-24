//! Per-supervisor tokens kept on disk for the supervisor container to read, one private directory per configured
//! supervisor.
//!
//! The directory `AGENTS_HOME/supervisors/<name>/` is what the supervisor container mounts, so its `token` file is
//! replaced atomically and the directories of supervisors no longer configured are removed at the next start.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::Path;

use agent_core::ids::SupervisorName;
use agent_core::protocol::ControlToken;

use super::TokenError;

/// Name of the directory under `AGENTS_HOME` that holds one directory per configured supervisor.
pub const SUPERVISORS_DIR: &str = "supervisors";

/// Name of the token file inside each supervisor's directory.
pub const SUPERVISOR_TOKEN_FILE: &str = "token";

/// Mode of the supervisors directory and each supervisor's directory: only the owner may list or enter them.
const DIR_MODE: u32 = 0o700;

/// Mode of a supervisor's token file: only the owner may read it.
const FILE_MODE: u32 = 0o600;

/// Writes one private token file per configured supervisor and removes the directories of supervisors no longer
/// configured.
///
/// Creates `home/supervisors` only when there are configured supervisors; when there are none and the directory is
/// empty, removes it as well. Existing configured token files are replaced atomically. Call on a blocking thread
/// while the daemon owns the home lock.
///
/// # Errors
/// [`TokenError::SupervisorWrite`] when a directory or token file cannot be created, written, synced or renamed;
/// [`TokenError::SupervisorList`] when an existing supervisors directory cannot be listed;
/// [`TokenError::SupervisorRemove`] when a stale supervisor directory cannot be removed.
pub fn write_supervisor_tokens(home: &Path, tokens: &BTreeMap<SupervisorName, ControlToken>) -> Result<(), TokenError> {
    let root = home.join(SUPERVISORS_DIR);
    if tokens.is_empty() {
        remove_stale_entries(&root, tokens)?;
        match fs::remove_dir(&root) {
            Ok(()) => {}
            // The usual case: there was no supervisors directory to remove.
            Err(source) if source.kind() == io::ErrorKind::NotFound => {}
            Err(source) => {
                return Err(TokenError::SupervisorRemove { path: root, source });
            }
        }
        return Ok(());
    }
    create_private_dir(&root)?;
    remove_stale_entries(&root, tokens)?;
    for (name, token) in tokens {
        let directory = root.join(name.as_str());
        create_private_dir(&directory)?;
        write_token_file(&directory.join(SUPERVISOR_TOKEN_FILE), token)?;
    }
    Ok(())
}

/// Creates `path` with private directory permissions, or makes an existing directory private.
fn create_private_dir(path: &Path) -> Result<(), TokenError> {
    let write_error = |source| TokenError::SupervisorWrite {
        path: path.to_path_buf(),
        source,
    };
    let created = fs::DirBuilder::new().mode(DIR_MODE).create(path);
    match created {
        Ok(()) => {}
        Err(source) if source.kind() == io::ErrorKind::AlreadyExists => {
            let metadata = fs::metadata(path).map_err(write_error)?;
            if !metadata.is_dir() {
                return Err(write_error(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "the path exists and is not a directory",
                )));
            }
        }
        Err(source) => return Err(write_error(source)),
    }
    fs::set_permissions(path, fs::Permissions::from_mode(DIR_MODE)).map_err(write_error)
}

/// Removes every entry of `root` that is not a currently configured supervisor's directory.
fn remove_stale_entries(root: &Path, tokens: &BTreeMap<SupervisorName, ControlToken>) -> Result<(), TokenError> {
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        // No supervisors directory means there is nothing stale to remove.
        Err(source) if source.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(source) => {
            return Err(TokenError::SupervisorList {
                path: root.to_path_buf(),
                source,
            });
        }
    };
    for entry in entries {
        let entry = entry.map_err(|source| TokenError::SupervisorList {
            path: root.to_path_buf(),
            source,
        })?;
        let configured = entry
            .file_name()
            .to_str()
            .and_then(|text| text.parse::<SupervisorName>().ok())
            .is_some_and(|name| tokens.contains_key(&name));
        if configured {
            continue;
        }
        let path = entry.path();
        let file_type = entry.file_type().map_err(|source| TokenError::SupervisorRemove {
            path: path.clone(),
            source,
        })?;
        let removed = if file_type.is_dir() {
            fs::remove_dir_all(&path)
        } else {
            fs::remove_file(&path)
        };
        match removed {
            Ok(()) => {}
            // Gone already is what was wanted.
            Err(source) if source.kind() == io::ErrorKind::NotFound => {}
            Err(source) => {
                return Err(TokenError::SupervisorRemove { path, source });
            }
        }
    }
    Ok(())
}

/// Atomically replaces `path` with `token` under private permissions.
fn write_token_file(path: &Path, token: &ControlToken) -> Result<(), TokenError> {
    let write = || -> io::Result<()> {
        let directory = path
            .parent()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "a token file needs a directory"))?;
        let mut file = tempfile::NamedTempFile::new_in(directory)?;
        file.as_file().set_permissions(fs::Permissions::from_mode(FILE_MODE))?;
        file.write_all(token.expose().as_bytes())?;
        file.flush()?;
        file.as_file().sync_all()?;
        file.persist(path).map_err(|failed| failed.error)?;
        fs::File::open(directory)?.sync_all()
    };
    write().map_err(|source| TokenError::SupervisorWrite {
        path: path.to_path_buf(),
        source,
    })
}
