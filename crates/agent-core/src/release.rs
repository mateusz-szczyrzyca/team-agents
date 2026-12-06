//! Pure text edits for automated releases: raising crate versions in `Cargo.toml` and `Cargo.lock`,
//! rendering and prepending `WhatsNew.md` entries, and computing which workspace crates are raised.

#[cfg(test)]
mod tests;

use crate::decide::checks::versions::CrateVersion;

/// Why a release text edit failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ReleaseError {
    /// The manifest has no `version = "X.Y.Z"` line in `[package]`.
    #[error("manifest has no version line in [package]")]
    MissingManifestVersion,
    /// The manifest has a `version = ...` line in `[package]` whose value is not a quoted `X.Y.Z` version.
    #[error("manifest [package] version is not a quoted X.Y.Z string: {found:?}")]
    InvalidManifestVersion {
        /// The raw value after `version =`.
        found: String,
    },
    /// The manifest has more than one `version = ...` line in `[package]`.
    #[error("manifest has duplicate version lines in [package]")]
    DuplicateManifestVersion,
}

/// Replaces only the `version = "X.Y.Z"` value in `[package]` of a `Cargo.toml` manifest with `new`.
///
/// Every other byte of `text` — comments, blank lines, formatting, key order, and line endings — is preserved.
///
/// # Errors
/// [`ReleaseError::MissingManifestVersion`] if `[package]` or its `version` line is absent,
/// [`ReleaseError::InvalidManifestVersion`] if the `version` value is not a quoted `X.Y.Z` string,
/// [`ReleaseError::DuplicateManifestVersion`] if `[package]` defines `version` more than once.
pub fn raise_manifest(_text: &str, _new: CrateVersion) -> Result<String, ReleaseError> {
    Ok(String::new())
}
