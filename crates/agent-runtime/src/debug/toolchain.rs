//! Read-only inspection of a repository's requested Rust toolchain.
use std::path::Path;
use std::time::Duration;

use crate::process::{CaptureLimits, ExitReport, capture};

/// Maximum repository toolchain file size, in bytes.
const TOOLCHAIN_BYTES: usize = 64 * 1024;
/// Maximum bytes captured per rustup stream; process capture uses a 64-bit byte count.
const LISTING_BYTES: u64 = 64 * 1024;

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
    /// Rustup did not report its configured default host.
    #[error("rustup did not report its default host")]
    HostMissing,
    /// The listing is not text.
    #[error("rustup toolchain list is not UTF-8")]
    Utf8(#[source] std::string::FromUtf8Error),
}

/// Describes the requested channel and whether rustup has it, without installing anything.
pub(super) async fn describe(worktree: &Path, rustup: &Path) -> Result<Option<String>, ToolchainError> {
    let Some(file) = crate::text_file::read_text_file(&worktree.join("rust-toolchain.toml"), TOOLCHAIN_BYTES)
        .await
        .map_err(ToolchainError::Read)?
    else {
        return Ok(None);
    };
    let channel = agent_core::sandbox::requested_rust_toolchain(&file.text).map_err(ToolchainError::Parse)?;
    let mut command = tokio::process::Command::new(rustup);
    command.args(["toolchain", "list"]);
    let result = capture(
        command,
        CaptureLimits {
            timeout: Duration::from_secs(10),
            max_bytes: LISTING_BYTES,
        },
    )
    .await
    .map_err(ToolchainError::Capture)?;
    if result.stdout.dropped != 0 || result.stderr.dropped != 0 {
        return Err(ToolchainError::TooLarge);
    }
    if result.exit != (ExitReport::Exited { code: 0 }) {
        return Err(ToolchainError::Listing { exit: result.exit });
    }
    let listing = String::from_utf8(result.stdout.bytes).map_err(ToolchainError::Utf8)?;
    let installed = listing.lines().any(|line| {
        line.split_whitespace()
            .next()
            .is_some_and(|name| installed_channel(name, &channel))
    });
    Ok(Some(format!("Rust toolchain: {channel}; installed: {installed}")))
}

/// Rustup qualifies official channels with a host triple; a dated nightly is a distinct channel.
fn installed_channel(name: &str, channel: &str) -> bool {
    name == channel
        || name
            .strip_prefix(channel)
            .and_then(|tail| tail.strip_prefix('-'))
            .is_some_and(|target| {
                target.chars().next().is_some_and(|first| first.is_ascii_alphabetic()) && target.split('-').count() >= 3
            })
}

#[cfg(test)]
mod tests;
