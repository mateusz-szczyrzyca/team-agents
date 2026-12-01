//! The messages an agent sends to `human` on the bus become notifications: the bus keeps them in its log and nothing
//! else reads them, so the owner reads the log at every look of the teams and notifies the human of each message once.
//!
//! The cursor of what was read is kept in `state.json`, so a restart of the daemon does not send a message again, and a
//! state written before the cursor starts at the end of the log: the messages written before are not sent.

use super::{Owner, OwnerError};

/// The most characters of a message that a notification carries; a longer message is cut and ends with `…`.
const MAX_TEXT_CHARS: usize = 2000;

/// `text` as a notification carries it: the text itself, or its first characters and `…` when it is longer than
/// [`MAX_TEXT_CHARS`].
fn cut(text: &str) -> String {
    text.to_owned()
}

impl Owner {
    /// Reads the messages the bus holds for the human since the cursor and notifies the human of each, in order.
    ///
    /// # Errors
    /// [`OwnerError`] when the state with the new cursor cannot be saved.
    pub(super) async fn tell_human_messages(&mut self) -> Result<(), OwnerError> {
        Ok(())
    }
}

#[cfg(test)]
mod tests;
