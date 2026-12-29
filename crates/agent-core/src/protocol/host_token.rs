//! Recognize host recovery credentials even before the daemon has observed their creation or rotation.

/// Distinguishes persistent host credentials from ordinary owner and supervisor credentials.
pub const PREFIX: &str = "hostctl_";
/// Random hexadecimal body length, excluding the prefix.
pub const HEX_BYTES: usize = 64;

/// Length of a complete credential at the beginning of `text`, including when followed by more text.
#[must_use]
pub fn match_len(text: &str) -> Option<usize> {
    let body = text.strip_prefix(PREFIX)?.get(..HEX_BYTES)?;
    body.bytes()
        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        .then_some(PREFIX.len().saturating_add(HEX_BYTES))
}
