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
    #[error("cannot query installed Rust toolchains")]
    Capture(#[source] crate::process::CaptureError),
    /// Rustup did not return a successful complete listing.
    #[error("rustup query failed: {exit:?}")]
    Listing {
        /// The observed process termination.
        exit: crate::process::ExitReport,
    },
    /// The bounded listing was truncated.
    #[error("rustup query exceeded the output limit")]
    TooLarge,
    /// Rustup did not report its configured default host.
    #[error("rustup did not report its default host")]
    HostMissing,
    /// The listing is not text.
    #[error("rustup query is not UTF-8")]
    Utf8(#[source] std::string::FromUtf8Error),
}

/// Describes the requested channel and whether rustup has it, without installing anything.
pub(super) async fn describe(worktree: &Path, rustup: &Path) -> Result<Option<String>, ToolchainError> {
    let Some(file) = crate::text_file::read_run_input(&worktree.join("rust-toolchain.toml"), TOOLCHAIN_BYTES)
        .await
        .map_err(ToolchainError::Read)?
    else {
        return Ok(None);
    };
    let channel = agent_core::sandbox::requested_rust_toolchain(&file.text).map_err(ToolchainError::Parse)?;
    let listing = query(rustup, &["toolchain", "list"]).await?;
    let installed = installed_channel(&listing, &channel, rustup).await?;
    Ok(Some(format!("Rust toolchain: {channel}; installed: {installed}")))
}

/// Exact custom names are meaningful; only rustup's actual host may qualify a requested channel.
async fn installed_channel(listing: &str, channel: &str, rustup: &Path) -> Result<bool, ToolchainError> {
    let names = || listing.lines().filter_map(|line| line.split_whitespace().next());
    if names().any(|name| name == channel) {
        return Ok(true);
    }
    let prefix = format!("{channel}-");
    if !names().any(|name| name.starts_with(&prefix)) {
        return Ok(false);
    }
    let report = query(rustup, &["show"]).await?;
    let host = report
        .lines()
        .find_map(|line| line.strip_prefix("Default host: "))
        .filter(|host| !host.is_empty())
        .ok_or(ToolchainError::HostMissing)?;
    let qualified = format!("{channel}-{host}");
    Ok(names().any(|name| name == qualified))
}

/// Queries rustup outside repository overrides without installing missing toolchains.
async fn query(rustup: &Path, args: &[&str]) -> Result<String, ToolchainError> {
    let mut command = tokio::process::Command::new(rustup);
    command
        .args(args)
        .current_dir("/")
        .env("RUSTUP_AUTO_INSTALL", "0")
        .env_remove("RUSTUP_TOOLCHAIN");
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
    String::from_utf8(result.stdout.bytes).map_err(ToolchainError::Utf8)
}

#[cfg(test)]
mod tests;
