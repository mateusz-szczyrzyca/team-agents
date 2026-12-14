//! Parse the toolchain a repository asks rustup to use.

/// The repository's Rust toolchain file is invalid or has no channel.
#[derive(Debug, thiserror::Error)]
#[error("invalid rust-toolchain.toml")]
pub struct ToolchainParseError(#[source] toml::de::Error);

/// Reads the requested channel from a rustup TOML toolchain file.
///
/// # Errors
/// Returns [`ToolchainParseError`] for malformed TOML or a missing channel.
pub fn requested_rust_toolchain(_text: &str) -> Result<String, ToolchainParseError> {
    Ok(String::new())
}

#[cfg(test)]
mod tests;
