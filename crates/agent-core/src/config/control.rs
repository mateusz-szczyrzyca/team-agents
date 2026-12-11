//! Configuration of the daemon's control socket: whether requests from the human's side must carry the owner's token.

use serde::Deserialize;

/// The `[control]` section.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Control {
    /// Whether a request of the command line or the dashboard without the owner's token is refused.
    require_token: bool,
}

impl Default for Control {
    fn default() -> Self {
        Self { require_token: false }
    }
}

impl Control {
    /// Whether the command line and the dashboard must present the owner's token from `control.token`.
    #[must_use]
    pub fn require_token(self) -> bool {
        // RED stub: reports the default whatever the section says.
        Self::default().require_token
    }
}

#[cfg(test)]
mod tests;
