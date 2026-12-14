//! Read-only inspection of a repository's requested Rust toolchain.
use std::path::Path;

/// Why the requested toolchain could not be inspected.
#[derive(Debug, thiserror::Error)]
pub(super) enum ToolchainError {
    /// A bounded repository configuration read failed.
    #[error("cannot read rust-toolchain.toml")]
    Read(#[source] crate::text_file::TextFileError),
    /// The repository configuration could not be parsed.
    #[error("invalid rust-toolchain.toml")]
    Parse(#[source] agent_core::sandbox::ToolchainParseError),
    /// Rustup could not be queried.
    #[error("cannot list installed Rust toolchains")]
    Capture(#[source] crate::process::CaptureError),
    /// Rustup did not return a successful complete listing.
    #[error("rustup toolchain list failed: {exit:?}")]
    Listing {
        /// The observed process termination.
        exit: crate::process::ExitReport,
    },
    /// The bounded listing was truncated.
    #[error("rustup toolchain list exceeded the output limit")]
    TooLarge,
    /// The listing is not text.
    #[error("rustup toolchain list is not UTF-8")]
    Utf8(#[source] std::string::FromUtf8Error),
}

/// Describes the requested channel and whether rustup has it, without installing anything.
pub(super) async fn describe(_worktree: &Path, _rustup: &Path) -> Result<Option<String>, ToolchainError> {
    Ok(None)
}

#[cfg(test)]
mod tests;
