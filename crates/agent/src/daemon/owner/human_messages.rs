//! The messages an agent sends to `human` on the bus become notifications: the bus keeps them in its log and nothing
//! else reads them, so the owner reads the log at every look of the teams and notifies the human of each message once.
//!
//! The cursor of what was read is kept in `state.json`, so a restart of the daemon does not send a message again, and a
//! state written before the cursor starts at the end of the log: the messages written before are not sent.

use agent_core::log::LogEvent;
use agent_core::prompt::{HarnessPrompt, Variables};
use agent_runtime::agentbus::{HumanMessage, log_end, messages_to_human};
use agent_runtime::process::error_chain;

use super::{Owner, OwnerError};

/// The most characters of a message that a notification carries; a longer message is cut and ends with `…`.
const MAX_TEXT_CHARS: usize = 2000;

/// `text` as a notification carries it: the text itself, or its first characters and `…` when it is longer than
/// [`MAX_TEXT_CHARS`].
fn cut(text: &str) -> String {
    if text.chars().count() <= MAX_TEXT_CHARS {
        return text.to_owned();
    }
    let mut cut: String = text.chars().take(MAX_TEXT_CHARS.saturating_sub(1)).collect();
    cut.push('\u{2026}');
    cut
}

impl Owner {
    /// Reads the messages the bus holds for the human since the cursor and notifies the human of each, in order.
    ///
    /// The first look of a state that has no cursor only sets it to the end of the log. A log that cannot be read is
    /// told once in the log of the daemon and tried again at the next look.
    ///
    /// # Errors
    /// [`OwnerError`] when the state with the new cursor cannot be saved.
    pub(super) async fn tell_human_messages(&mut self) -> Result<(), OwnerError> {
        let bus_dir = self.parts.bus.bus_dir();
        let cursor = self.parts.state.human_messages_cursor();
        let read = match cursor {
            None => log_end(&bus_dir).map(|end| (Vec::new(), end)),
            Some(cursor) => messages_to_human(&bus_dir, cursor).map(|read| (read.messages, read.cursor)),
        };
        let (messages, next) = match read {
            Ok(read) => read,
            Err(error) => {
                // The same fault at every look would fill the log: it is told when it begins.
                if !self.human_log_unreadable {
                    tracing::warn!(
                        error = %error_chain(&error),
                        "the messages of the bus for the human cannot be read; the next look tries again"
                    );
                }
                self.human_log_unreadable = true;
                return Ok(());
            }
        };
        self.human_log_unreadable = false;
        for message in &messages {
            self.notify_human_message(message).await;
        }
        if cursor == Some(next) {
            return Ok(());
        }
        self.parts.state.set_human_messages_cursor(next);
        // Lines for other readers move the cursor too, and the bus writes them all the time: the state is rewritten for
        // the first cursor and for the messages that were sent, and the lines in between travel with the next save.
        // A restart that loses them only reads those lines again.
        if cursor.is_none() || !messages.is_empty() {
            self.save().await?;
        }
        Ok(())
    }

    /// Sends the notification of one message to the human; a notice that cannot be made or sent is logged, and the
    /// owner goes on with the next message.
    async fn notify_human_message(&mut self, message: &HumanMessage) {
        let values = Variables::new()
            .with("from", message.from.as_str())
            .and_then(|v| v.with("team", message.team.as_str()))
            .and_then(|v| v.with("text", cut(&message.text)));
        let rendered = values.map_err(|error| error_chain(&error)).and_then(|values| {
            self.parts
                .texts
                .render(HarnessPrompt::NoticeMessageToHuman, &values)
                .map_err(|error| error_chain(&error))
        });
        match rendered {
            Ok(text) => {
                let (title, body) = text.split_once('\n').unwrap_or((text.as_str(), ""));
                self.deliver(title, body.trim(), "notice of a message to the human")
                    .await;
            }
            Err(error) => tracing::warn!(
                event = LogEvent::NotificationFailed.as_str(),
                from = %message.from,
                error = %error,
                "cannot render the notice of a message to the human"
            ),
        }
    }
}

#[cfg(test)]
mod look_tests;
#[cfg(test)]
mod tests;
