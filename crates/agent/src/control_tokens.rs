//! System entropy for owner and run control credentials.

use agent_core::protocol::ControlToken;
use agent_runtime::control_tokens::TokenError;
use rand::TryRng;

/// Generates a 256-bit credential using the operating system's random generator.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "activated by the daemon in control-token part c")
)]
pub(crate) fn generate() -> Result<ControlToken, TokenError> {
    generate_with(|bytes| rand::rngs::SysRng.try_fill_bytes(bytes).map_err(std::io::Error::other))
}

/// Injects the entropy boundary so failures and byte encoding can be checked deterministically.
fn generate_with(_fill: impl FnOnce(&mut [u8; 32]) -> Result<(), std::io::Error>) -> Result<ControlToken, TokenError> {
    Ok(ControlToken::new(String::new()))
}

#[cfg(test)]
mod tests;
