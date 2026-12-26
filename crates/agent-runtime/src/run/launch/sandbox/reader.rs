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
    let mut names = names.to_vec();
    for name in [
        "codex",
        "codex-code-mode-host",
        "codex-exec-server",
        "agentbus",
        "env",
        "awk",
        "sed",
        "wc",
        "tr",
    ] {
        names.push(name.parse().map_err(|source| RunError::SandboxProgram {
            path: PathBuf::from(name),
            source,
        })?);
    }
    let mut programs = resolve(&names, &env.path_dirs).await?;
    programs.log_missing(id);
    add_interpreters(&mut programs).await?;
    let mut closed = closed_folders(agent, env)?;
    closed.extend(go_toolchain_folders(std::path::Path::new("/usr/lib")).await?);
    let mut roots = library_roots().await?;
    roots.extend(
        [
            "/etc/ld.so.cache",
            "/etc/ssl",
            "/etc/resolv.conf",
            "/etc/hosts",
            "/etc/nsswitch.conf",
            "/etc/localtime",
            "/proc",
            "/sys/devices/system/cpu",
            "/dev/urandom",
            "/dev/random",
        ]
        .map(PathBuf::from),
    );
    let readable = readable_places(LibraryPlaces {
        roots: &roots,
        closed: &closed,
    })
    .await?;
    let rules = agent_core::sandbox::reader_rules_for_places(
        task,
        agent,
        env,
        agent_core::sandbox::ReaderPlaces {
            programs: programs.paths.clone(),
            readable,
        },
    );
    for grants in [rules.writable(), rules.writable_no_remove()] {
        refuse_writable_places(WritablePlaces {
            programs: &programs.paths,
            writable: grants,
        })
        .await?;
        for place in grants {
            let place = resolve_through_links(place.as_path()).await?;
            for path in task
                .worktree
                .iter()
                .chain(task.git_common_dir.iter())
                .chain(task.git_worktree_dir.iter())
            {
                let path = resolve_through_links(path.as_path()).await?;
                if path.starts_with(&place) || place.starts_with(&path) {
                    return Err(RunError::ReaderWritableProtected { path, place });
                }
            }
        }
    }
    for place in rules
        .readable()
        .unwrap_or_default()
        .iter()
        .chain(rules.writable())
        .chain(rules.writable_no_remove())
    {
        let path = resolve_through_links(place.as_path()).await?;
        if programs.paths.iter().any(|program| program.as_path() == path) {
            continue;
        }
        for closed in &closed {
            let closed = resolve_through_links(closed).await?;
            if path.starts_with(&closed) || closed.starts_with(&path) {
                return Err(RunError::ReaderClosedPlace { path, closed });
            }
        }
    }
    Ok(rules)
}
/// Adds validated executable ELF interpreter files to canonical program grants.
async fn add_interpreters(programs: &mut Programs) -> Result<(), RunError> {
    let original = programs.paths.clone();
    for program in original {
        let bytes = prefix(program.as_path(), 65536).await?;
        if let Some(loader) =
            agent_core::sandbox::elf_interpreter(&bytes).map_err(|source| RunError::ReaderInterpreter {
                path: program.as_path().to_owned(),
                source,
            })?
        {
            let loader = absolute(std::path::Path::new(loader)).map_err(|source| RunError::LayDown {
                path: PathBuf::from(loader),
                source: io::Error::new(io::ErrorKind::InvalidInput, source),
            })?;
            let path = tokio::fs::canonicalize(loader.as_path())
                .await
                .map_err(|source| RunError::LayDown {
                    path: loader.as_path().to_owned(),
                    source,
                })?;
            let metadata = tokio::fs::metadata(&path).await.map_err(|source| RunError::LayDown {
                path: path.clone(),
                source,
            })?;
            if !metadata.is_file() || metadata.permissions().mode() & 0o111 == 0 {
                return Err(RunError::LayDown {
                    path,
                    source: io::Error::new(io::ErrorKind::InvalidInput, "interpreter is not an executable file"),
                });
            }
            let path = absolute(&path)?;
            if !programs.paths.contains(&path) {
                programs.paths.push(path);
            }
        }
    }
    Ok(())
}
/// Lists program and toolchain folders that must never receive broad readable grants.
fn closed_folders(
    agent: &agent_core::sandbox::AgentSandboxConfig,
    env: &agent_core::sandbox::RunEnvironment,
) -> Result<Vec<PathBuf>, RunError> {
    let mut closed = [
        "/usr/bin",
        "/bin",
        "/sbin",
        "/usr/sbin",
        "/usr/local/bin",
        "/usr/libexec",
        "/usr/lib/git-core",
        "/usr/lib/cargo",
        "/usr/lib/apt",
        "/usr/lib/openssh",
        "/usr/local/go",
        "/usr/lib/go",
    ]
    .map(PathBuf::from)
    .to_vec();
    closed.extend(env.path_dirs.iter().map(|path| path.as_path().to_owned()));
    closed.push(env.home.as_path().join(".rustup/toolchains"));
    for name in ["RUSTUP_HOME", "GOROOT"] {
        if let Some(value) = agent
            .account_env
            .iter()
            .find_map(|(key, value)| (key.as_str() == name).then_some(value))
        {
            closed.push(absolute(std::path::Path::new(value))?.as_path().to_owned());
        }
    }
    Ok(closed)
}
/// Discovers the system Go toolchain entries under a library folder.
async fn go_toolchain_folders(root: &std::path::Path) -> Result<Vec<PathBuf>, RunError> {
    let mut entries = match tokio::fs::read_dir(root).await {
        Ok(entries) => entries,
        Err(source) if source.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(source) => {
            return Err(RunError::LayDown {
                path: root.to_owned(),
                source,
            });
        }
    };
    let mut folders = Vec::new();
    while let Some(entry) = entries.next_entry().await.map_err(|source| RunError::LayDown {
        path: root.to_owned(),
        source,
    })? {
        if entry
            .file_name()
            .to_str()
            .is_some_and(|name| name == "go" || name.starts_with("go-"))
        {
            folders.push(entry.path());
        }
    }
    Ok(folders)
}
/// Reads only the bounded prefix needed for interpreter and loader configuration discovery.
async fn prefix(path: &std::path::Path, limit: u64) -> Result<Vec<u8>, RunError> {
    use tokio::io::AsyncReadExt as _;
    let file = tokio::fs::File::open(path).await.map_err(|source| RunError::LayDown {
        path: path.to_owned(),
        source,
    })?;
    let mut bytes = Vec::new();
    file.take(limit)
        .read_to_end(&mut bytes)
        .await
        .map_err(|source| RunError::LayDown {
            path: path.to_owned(),
            source,
        })?;
    Ok(bytes)
}
/// Includes standard shared-library roots and the system loader's conventional configuration directory.
async fn library_roots() -> Result<Vec<PathBuf>, RunError> {
    let mut roots = [
        "/lib",
        "/lib64",
        "/lib32",
        "/libx32",
        "/usr/lib",
        "/usr/lib64",
        "/usr/lib32",
        "/usr/libx32",
        "/usr/local/lib",
    ]
    .map(PathBuf::from)
    .to_vec();
    let directory = PathBuf::from("/etc/ld.so.conf.d");
    let mut files = vec![PathBuf::from("/etc/ld.so.conf")];
    match tokio::fs::read_dir(&directory).await {
        Ok(mut entries) => {
            while let Some(entry) = entries.next_entry().await.map_err(|source| RunError::LayDown {
                path: directory.clone(),
                source,
            })? {
                if files.len() >= 128 {
                    return Err(RunError::LayDown {
                        path: directory,
                        source: io::Error::other("too many loader configuration files"),
                    });
                }
                if entry.path().extension().is_some_and(|ext| ext == "conf") {
                    files.push(entry.path());
                }
            }
        }
        Err(source) if source.kind() == io::ErrorKind::NotFound => {}
        Err(source) => {
            return Err(RunError::LayDown {
                path: directory,
                source,
            });
        }
    }
    for file in files {
        let bytes = match prefix(&file, 65537).await {
            Ok(bytes) => bytes,
            Err(RunError::LayDown { source, .. }) if source.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        if bytes.len() > 65536 {
            return Err(RunError::LayDown {
                path: file,
                source: io::Error::other("loader configuration exceeds 64 KiB"),
            });
        }
        let text = std::str::from_utf8(&bytes).map_err(|source| RunError::LayDown {
            path: file,
            source: io::Error::new(io::ErrorKind::InvalidData, source),
        })?;
        for line in text.lines() {
            let value = line.split('#').next().unwrap_or_default().trim();
            if value.starts_with('/') {
                roots.push(PathBuf::from(value));
            }
        }
    }
    Ok(roots)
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
/// Canonical library roots and canonical program folders to exclude.
struct LibraryPlaces<'a> {
    /// Roots permitted to contribute readable paths.
    roots: &'a [PathBuf],
    /// Canonical program folders that must remain closed.
    closed: &'a [PathBuf],
}
/// Splits named library roots around program folders.
async fn readable_places(places: LibraryPlaces<'_>) -> Result<Vec<AbsolutePath>, RunError> {
    readable_roots(places.roots, places.closed).await
}
/// Canonical executable files and writable grants checked for overlap.
struct WritablePlaces<'a> {
    /// Files that must never be writable.
    programs: &'a [AbsolutePath],
    /// Writable places that must not contain program files.
    writable: &'a [AbsolutePath],
}
/// Checks named writable and executable places.
async fn refuse_writable_places(places: WritablePlaces<'_>) -> Result<(), RunError> {
    refuse_writable(places.programs, places.writable).await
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
    let allowed_roots = pending.clone();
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
                Ok(child) => {
                    if !path.starts_with(&child) && allowed_roots.iter().any(|root| child.starts_with(root)) {
                        pending.push(child);
                    }
                }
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
