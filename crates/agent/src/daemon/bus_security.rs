//! Preparation of trusted process inputs for the later daemon-hosted bus.

use agent_core::config::AbsolutePath;
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::path::Path;

/// System directories admitted to the hosted bus's executable search path.
pub(super) const SYSTEM_PATH: [&str; 4] = ["/usr/bin", "/bin", "/usr/sbin", "/sbin"];

/// Named daemon-owned absolute paths admitted to the hosted bus environment.
#[derive(Debug, Clone, Copy)]
pub(super) struct BusEnvironmentPaths<'a> {
    /// Daemon's state directory.
    pub(super) agents_home: &'a AbsolutePath,
    /// Protected home directory.
    pub(super) home: &'a AbsolutePath,
    /// Directory containing the trusted daemon executable.
    pub(super) binary_dir: &'a AbsolutePath,
}

/// Builds an environment whose search directories cannot be empty or relative.
pub(super) fn build_environment(
    paths: BusEnvironmentPaths<'_>,
    startup: &BTreeMap<OsString, OsString>,
) -> Result<BTreeMap<OsString, OsString>, std::env::JoinPathsError> {
    let path = std::env::join_paths(
        std::iter::once(paths.binary_dir.as_path()).chain(SYSTEM_PATH.into_iter().map(Path::new)),
    )?;
    Ok(BTreeMap::from([
        (
            OsString::from("AGENTS_HOME"),
            paths.agents_home.as_path().as_os_str().to_owned(),
        ),
        (OsString::from("HOME"), paths.home.as_path().as_os_str().to_owned()),
        (
            OsString::from("LANG"),
            startup
                .get(OsStr::new("LANG"))
                .cloned()
                .unwrap_or_else(|| OsString::from("C")),
        ),
        (OsString::from("PATH"), path),
        (
            OsString::from(crate::environment::HOSTED_BUS_VARIABLE),
            OsString::from("1"),
        ),
    ]))
}

#[cfg(test)]
mod tests;

pub(super) mod programs;
