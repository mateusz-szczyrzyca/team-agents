//! The messages an agent sends to `human` on the bus become notifications: the bus keeps them in its log and nothing
//! else reads them, so the owner reads the log at every look of the teams and notifies the human of each message once.
//!
//! The cursor of what was read is kept in `state.json`, so a restart of the daemon does not send a message again, and a
//! state written before the cursor starts at the end of the log: the messages written before are not sent.

use agent_core::log::LogEvent;
use agent_core::prompt::{HarnessPrompt, Variables};
use agent_runtime::agentbus::{HumanMessage, HumanMessages, HumanMessagesError, log_end, messages_to_human};
use agent_runtime::process::error_chain;

use super::disk::NotDelivered;
use super::{Owner, OwnerError, round_state};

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

/// Why the log of the bus could not be read for the messages to the human.
#[derive(Debug, thiserror::Error)]
enum HumanLogError {
    /// The log could not be opened, measured or read.
    #[error(transparent)]
    Read(#[from] HumanMessagesError),
    /// The thread that reads the log failed.
    #[error("the thread that reads the messages of the bus for the human failed")]
    Worker {
        /// How it failed.
        source: tokio::task::JoinError,
    },
}

impl Owner {
    /// Reads the messages the bus holds for the human since the cursor and notifies the human of each, in order.
    ///
    /// The first look of a state that has no cursor only sets it to the end of the log. A log that cannot be read is
    /// told once in the log of the daemon and tried again at the next look. A message whose notification could not be
    /// written keeps the cursor before it: it, and the ones after it, are sent at the next look, and the ones before
    /// it are not sent again. A log shorter than the cursor moves the saved cursor back.
    ///
    /// # Errors
    /// [`OwnerError`] when the state with the new cursor cannot be saved.
    pub(super) async fn tell_human_messages(&mut self) -> Result<(), OwnerError> {
        let cursor = self.parts.state.human_messages_cursor();
        let read = match self.read_human_log(cursor).await {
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
        let mut next = read.cursor;
        let mut sent = false;
        let mut delivered_to = cursor.unwrap_or(read.cursor);
        for (message, end) in read.messages.iter().zip(&read.ends) {
            if self.notify_human_message(message).await.is_err() {
                next = delivered_to;
                break;
            }
            sent = true;
            delivered_to = *end;
        }
        if cursor == Some(next) {
            return Ok(());
        }
        let moved_back = cursor.is_some_and(|before| next < before);
        self.parts.state.set_human_messages_cursor(next);
        // Lines for other readers move the cursor too, and the bus writes them all the time: the state is rewritten for
        // the first cursor, for the messages that were sent and for a cursor that moved back (a restart would read the
        // old one against a shorter log), and the lines in between travel with the next save. A restart that loses
        // them only reads those lines again.
        if cursor.is_none() || sent || moved_back {
            self.save().await?;
        }
        Ok(())
    }

    /// Reads the log on a thread of its own: it is a file read, and the owner must not wait for the disk. The first
    /// look (no `cursor`) reads only the length.
    async fn read_human_log(&self, cursor: Option<u64>) -> Result<HumanMessages, HumanLogError> {
        let bus_dir = self.parts.bus.bus_dir();
        let read = tokio::task::spawn_blocking(move || match cursor {
            None => log_end(&bus_dir).map(|end| HumanMessages {
                messages: Vec::new(),
                ends: Vec::new(),
                cursor: end,
            }),
            Some(cursor) => messages_to_human(&bus_dir, cursor),
        })
        .await
        .map_err(|source| HumanLogError::Worker { source })?;
        Ok(read?)
    }

    /// The team a message belongs to: the one the line names, or the only open team the sender is in. The bus writes
    /// no team for a message to the human, so a sender in no open team, or in several, has none.
    fn team_of_message(&self, message: &HumanMessage) -> String {
        if !message.team.is_empty() {
            return message.team.clone();
        }
        let mut open = self.parts.state.teams().iter().filter(|team| {
            !round_state::is_stopped(team)
                && team
                    .crew()
                    .roster()
                    .iter()
                    .any(|(_, member)| member.agent().name() == message.from.as_str())
        });
        match (open.next(), open.next()) {
            (Some(team), None) => team.id().to_string(),
            _ => String::new(),
        }
    }

    /// Sends the notification of one message to the human. A notice that cannot be made is logged and dropped, and the
    /// owner goes on with the next message; one the notifier could not write is [`NotDelivered`], to be sent again.
    async fn notify_human_message(&mut self, message: &HumanMessage) -> Result<(), NotDelivered> {
        let values = Variables::new()
            .with("from", message.from.as_str())
            .and_then(|v| v.with("team", self.team_of_message(message)))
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
                self.try_deliver(title, body.trim(), "notice of a message to the human")
                    .await
            }
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::NotificationFailed.as_str(),
                    from = %message.from,
                    error = %error,
                    "cannot render the notice of a message to the human"
                );
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod look_tests;
#[cfg(test)]
mod tests;
