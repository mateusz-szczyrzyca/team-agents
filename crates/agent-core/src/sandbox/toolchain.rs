//! Parse the toolchain a repository asks rustup to use.

/// The repository's Rust toolchain file is invalid or has no channel.
#[derive(Debug, thiserror::Error)]
#[error("invalid rust-toolchain.toml")]
pub struct ToolchainParseError(
    /// Original parser error, including the location in the repository file.
    #[source]
    toml::de::Error,
);

/// The channel selection; components and targets do not change its installed identity.
#[derive(Debug, serde::Deserialize)]
struct ToolchainFile {
    /// Rustup's toolchain table.
    toolchain: Channel,
}

/// A channel name, including an optional date or target triple.
#[derive(Debug, serde::Deserialize)]
struct Channel {
    /// Channel requested by the repository.
    channel: String,
}

/// Reads the requested channel from a rustup TOML toolchain file.
///
/// # Errors
/// Returns [`ToolchainParseError`] for malformed TOML or a missing channel.
pub fn requested_rust_toolchain(text: &str) -> Result<String, ToolchainParseError> {
    let file: ToolchainFile = toml::from_str(text).map_err(ToolchainParseError)?;
    Ok(file.toolchain.channel)
}

#[cfg(test)]
mod tests;
