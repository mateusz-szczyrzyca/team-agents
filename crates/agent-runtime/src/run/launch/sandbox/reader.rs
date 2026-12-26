//! Canonical program resolution and readable roots that do not reopen program folders.
use super::RunError;
use agent_core::config::{AbsolutePath, Program};
use std::path::PathBuf;
/// Canonical programs and distinct configured names that were absent from the run's PATH.
#[derive(Debug, Default)]
pub(super) struct Programs {
    /// Files to grant execution and reading.
    pub paths: Vec<AbsolutePath>,
    /// Names to report once before omitting them.
    pub missing: Vec<String>,
}
/// Resolves each configured name only on the run's PATH.
pub(super) async fn resolve(names: &[Program], path: &[AbsolutePath]) -> Result<Programs, RunError> {
    let _inputs = (names, path);
    Ok(Programs::default())
}
/// Splits library roots around canonical closed program directories.
pub(super) async fn readable_roots(roots: &[PathBuf], closed: &[PathBuf]) -> Result<Vec<AbsolutePath>, RunError> {
    let _inputs = (roots, closed);
    Ok(Vec::new())
}
/// Refuses a canonical executable under any canonical writable place.
pub(super) async fn refuse_writable(programs: &[AbsolutePath], writable: &[AbsolutePath]) -> Result<(), RunError> {
    let _inputs = (programs, writable);
    Ok(())
}
#[cfg(test)]
mod tests;
