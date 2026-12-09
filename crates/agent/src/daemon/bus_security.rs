//! Preparation of trusted process inputs for the later daemon-hosted bus.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::Path;

/// Builds the complete environment of a hosted bus from daemon-owned paths and a startup snapshot.
///
/// # Errors
/// Returns a path-list error if the daemon binary directory cannot be represented in `PATH`.
#[cfg_attr(not(test), expect(dead_code, reason = "wired to the hosted bus in part 1.1d"))]
fn bus_environment(
    _agents_home: &Path,
    _home: &Path,
    _binary_dir: &Path,
    _startup: &BTreeMap<OsString, OsString>,
) -> Result<BTreeMap<OsString, OsString>, std::env::JoinPathsError> {
    Ok(BTreeMap::new())
}

#[cfg(test)]
mod tests;
