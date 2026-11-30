//! The model pages: every configured agent and investigator, and one page for each of them.

use agent_core::local_time::Zone;
use agent_core::state::{KeptReading, Timestamp};

/// The limits line of an account: both windows, `5h` first, each as `5h 62% (resets 15:30, read 3 min ago)` or as the
/// label and a dash when no live reading has the window.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "wired by the model routes in the next commit")
)]
pub(crate) fn limits_line(_kept: &[KeptReading], _now: Timestamp, _zone: Zone) -> String {
    String::new()
}

#[cfg(test)]
mod tests;
