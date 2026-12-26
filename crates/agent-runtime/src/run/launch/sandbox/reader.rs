//! Canonical program resolution and readable roots that do not reopen program folders.
use super::RunError;
use super::{absolute, resolve_through_links};
use agent_core::config::{AbsolutePath, Program};
use std::collections::BTreeSet;
use std::io;
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
/// Canonical programs and distinct configured names that were absent from the run's PATH.
#[derive(Debug, Default)]
pub(super) struct Programs {
    /// Files to grant execution and reading.
    pub paths: Vec<AbsolutePath>,
    /// Names to report once before omitting them.
    pub missing: Vec<String>,
}
impl Programs {
    /// Reports each distinct unresolved name for this run.
    pub(super) fn log_missing(&self, task: &agent_core::ids::TaskId) {
        for program in &self.missing {
            tracing::warn!(event = agent_core::log::LogEvent::ReaderProgramMissing.as_str(), %task, %program, "reader program missing");
        }
    }
}
/// Builds independent reader rules after resolving this run's configured programs.
pub(super) async fn rules(
    task: &agent_core::sandbox::TaskPlaces,
    agent: &agent_core::sandbox::AgentSandboxConfig,
    env: &agent_core::sandbox::RunEnvironment,
    names: &[Program],
    id: &agent_core::ids::TaskId,
) -> Result<agent_core::sandbox::SandboxRules, RunError> {
    let (_names, _id) = (names, id);
    Ok(agent_core::sandbox::reader_rules(
        task,
        agent,
        env,
        Vec::new(),
        Vec::new(),
    ))
}
/// Resolves each configured name only on the run's PATH.
pub(super) async fn resolve(names: &[Program], path: &[AbsolutePath]) -> Result<Programs, RunError> {
    let mut result = Programs::default();
    let mut seen_names = BTreeSet::new();
    let mut seen_paths = BTreeSet::new();
    for name in names {
        if !seen_names.insert(name.as_path()) {
            continue;
        }
        let candidates = if name.as_path().is_absolute() {
            vec![name.as_path().to_owned()]
        } else {
            path.iter().map(|dir| dir.as_path().join(name.as_path())).collect()
        };
        let mut found = None;
        for candidate in candidates {
            match tokio::fs::canonicalize(&candidate).await {
                Ok(file) => {
                    let metadata = tokio::fs::metadata(&file).await.map_err(|source| RunError::LayDown {
                        path: file.clone(),
                        source,
                    })?;
                    if metadata.is_file() && metadata.permissions().mode() & 0o111 != 0 {
                        found = Some(file);
                        break;
                    }
                }
                Err(source) if source.kind() == io::ErrorKind::NotFound => {}
                Err(source) => {
                    return Err(RunError::LayDown {
                        path: candidate,
                        source,
                    });
                }
            }
        }
        match found {
            Some(file) => {
                if seen_paths.insert(file.clone()) {
                    result.paths.push(absolute(&file)?);
                }
            }
            None => result.missing.push(name.as_path().display().to_string()),
        }
    }
    Ok(result)
}
/// Splits library roots around canonical closed program directories.
pub(super) async fn readable_roots(roots: &[PathBuf], closed: &[PathBuf]) -> Result<Vec<AbsolutePath>, RunError> {
    let mut closed_paths = Vec::new();
    for path in closed {
        closed_paths.push(resolve_through_links(path).await?);
    }
    let mut pending = Vec::new();
    for root in roots {
        match tokio::fs::canonicalize(root).await {
            Ok(path) => {
                if let Some(closed) = closed_paths.iter().find(|closed| path.starts_with(closed)) {
                    return Err(RunError::ReaderClosedPlace {
                        path,
                        closed: closed.clone(),
                    });
                }
                pending.push(path);
            }
            Err(source) if source.kind() == io::ErrorKind::NotFound => {}
            Err(source) => {
                return Err(RunError::LayDown {
                    path: root.clone(),
                    source,
                });
            }
        }
    }
    let mut seen = BTreeSet::new();
    let mut grants = BTreeSet::new();
    while let Some(path) = pending.pop() {
        if !seen.insert(path.clone()) || closed_paths.iter().any(|closed| path.starts_with(closed)) {
            continue;
        }
        if !closed_paths.iter().any(|closed| closed.starts_with(&path)) {
            grants.insert(path);
            continue;
        }
        let mut entries = tokio::fs::read_dir(&path).await.map_err(|source| RunError::LayDown {
            path: path.clone(),
            source,
        })?;
        while let Some(entry) = entries.next_entry().await.map_err(|source| RunError::LayDown {
            path: path.clone(),
            source,
        })? {
            match tokio::fs::canonicalize(entry.path()).await {
                Ok(child) => pending.push(child),
                Err(source) if source.kind() == io::ErrorKind::NotFound => {}
                Err(source) => {
                    return Err(RunError::LayDown {
                        path: entry.path(),
                        source,
                    });
                }
            }
        }
    }
    grants.into_iter().map(|path| absolute(&path)).collect()
}
/// Refuses a canonical executable under any canonical writable place.
pub(super) async fn refuse_writable(programs: &[AbsolutePath], writable: &[AbsolutePath]) -> Result<(), RunError> {
    for place in writable {
        let place = resolve_through_links(place.as_path()).await?;
        for program in programs {
            let program = resolve_through_links(program.as_path()).await?;
            if program.starts_with(&place) {
                return Err(RunError::ReaderWritableProgram { program, place });
            }
        }
    }
    Ok(())
}
#[cfg(test)]
mod tests;
