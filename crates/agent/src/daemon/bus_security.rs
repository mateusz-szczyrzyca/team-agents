//! Preparation of trusted process inputs for the later daemon-hosted bus.

use agent_core::config::AbsolutePath;
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::path::Path;

/// System directories admitted to the hosted bus's executable search path.
const SYSTEM_PATH: [&str; 4] = ["/usr/bin", "/bin", "/usr/sbin", "/sbin"];

/// Named daemon-owned absolute paths admitted to the hosted bus environment.
#[cfg_attr(not(test), expect(dead_code, reason = "wired to the hosted bus in part 1.1d"))]
#[derive(Debug)]
struct BusEnvironmentPaths<'a> {
    /// Daemon's state directory.
    agents_home: &'a AbsolutePath,
    /// Protected home directory.
    home: &'a AbsolutePath,
    /// Directory containing the trusted daemon executable.
    binary_dir: &'a AbsolutePath,
}

/// Builds an environment whose search directories cannot be empty or relative.
#[cfg_attr(not(test), expect(dead_code, reason = "wired to the hosted bus in part 1.1d"))]
fn build_environment(
    paths: BusEnvironmentPaths<'_>,
    startup: &BTreeMap<OsString, OsString>,
) -> Result<BTreeMap<OsString, OsString>, std::env::JoinPathsError> {
    bus_environment(
        paths.agents_home.as_path(),
        paths.home.as_path(),
        paths.binary_dir.as_path(),
        startup,
    )
}

/// Builds the complete environment of a hosted bus from daemon-owned paths and a startup snapshot.
///
/// # Errors
/// Returns a path-list error if the daemon binary directory cannot be represented in `PATH`.
#[cfg_attr(not(test), expect(dead_code, reason = "wired to the hosted bus in part 1.1d"))]
fn bus_environment(
    agents_home: &Path,
    home: &Path,
    binary_dir: &Path,
    startup: &BTreeMap<OsString, OsString>,
) -> Result<BTreeMap<OsString, OsString>, std::env::JoinPathsError> {
    let path = std::env::join_paths(std::iter::once(binary_dir).chain(SYSTEM_PATH.into_iter().map(Path::new)))?;
    Ok(BTreeMap::from([
        (OsString::from("AGENTS_HOME"), agents_home.as_os_str().to_owned()),
        (OsString::from("HOME"), home.as_os_str().to_owned()),
        (
            OsString::from("LANG"),
            startup
                .get(OsStr::new("LANG"))
                .cloned()
                .unwrap_or_else(|| OsString::from("C")),
        ),
        (OsString::from("PATH"), path),
    ]))
}

#[cfg(test)]
mod tests;

mod programs;
