//! Acknowledged, redacted appends to the daemon's global supervisors room.
use super::{History, PersistLogError, locked};
use agent_core::history::Cut;
use agent_core::log::{LogEvent, LogRecord};
use agent_core::state::{InvalidRoomText, RoomEntry, State};
use std::collections::BTreeMap;
use std::num::NonZeroUsize;

/// Why a room entry could not be accepted; state remains unchanged on failure.
#[derive(Debug, thiserror::Error)]
pub enum RoomAppendError {
    /// Redaction expanded text beyond the room byte limit.
    #[error(transparent)]
    Text(#[from] InvalidRoomText),
    /// The entry could not be encoded for history.
    #[error("cannot encode room entry")]
    Encode(#[from] serde_json::Error),
    /// Acknowledged history persistence failed.
    #[error(transparent)]
    History(#[from] PersistLogError),
}
impl History {
    /// Redacts an action summary before bounding its excerpt for the room.
    /// # Errors
    /// Returns [`InvalidRoomText`] if the bounded excerpt exceeds the room limit.
    pub fn bounded_room_text(&self, text: &str) -> Result<agent_core::state::RoomText, InvalidRoomText> {
        let redacted = locked(&self.shared.redactor).room_text(text);
        // Four bytes per scalar plus the suffix stay below RoomText's 16 KiB limit.
        // Mask the complete input first: a cut through a credential must not retain its prefix.
        let mut characters = redacted.chars();
        let mut excerpt: String = characters.by_ref().take(4000).collect();
        if characters.next().is_some() {
            excerpt.push_str(" [truncated]");
        }
        excerpt.try_into()
    }

    /// Checks structured room identities against the current shared secret registry.
    /// # Errors
    /// Returns [`PersistLogError::SecretIdentity`] if masking would change an identity or the mask marker.
    pub fn check_room_identities(&self, identities: &[&str]) -> Result<(), PersistLogError> {
        check_identities(&locked(&self.shared.redactor), identities)
    }

    /// Redacts and persists an entry before retaining it in state.
    ///
    /// The daemon supplies its authenticated author and configured retention bound.
    /// Cancellation can leave a committed history entry without its state copy.
    /// # Errors
    /// Returns [`RoomAppendError`] for oversized redacted text, encoding or history failures.
    pub async fn append_room(
        &self,
        state: &mut State,
        mut entry: RoomEntry,
        keep: NonZeroUsize,
    ) -> Result<(), RoomAppendError> {
        let redactor = locked(&self.shared.redactor).clone();
        let author: String = entry.from.clone().into();
        let id = entry.id.to_string();
        let recipient = entry.to.as_ref().map(|to| format!("supervisor:{}", to.supervisor()));
        let reply = entry.reply_to.as_ref().map(ToString::to_string);
        let mut identities = vec![id.as_str(), author.as_str()];
        identities.extend(recipient.as_deref());
        identities.extend(reply.as_deref());
        check_identities(&redactor, &identities)?;
        entry.text = redactor.room_text(entry.text.as_str()).try_into()?;
        let record = LogRecord {
            at: entry.at,
            module: "agent::supervision".to_owned(),
            event: LogEvent::RoomPosted,
            team: None,
            task: None,
            message: entry.text.as_str().to_owned(),
            fields: BTreeMap::from([("entry".to_owned(), serde_json::to_value(&entry)?)]),
            cut: Cut::default(),
        };
        self.persist_log(record).await?;
        state.record_room(entry, keep);
        Ok(())
    }
}
/// Uses one redactor snapshot for identity validation and the subsequent text masking.
fn check_identities(redactor: &super::super::redact::Redactor, identities: &[&str]) -> Result<(), PersistLogError> {
    if redactor.contains("***") || identities.iter().any(|identity| redactor.contains(identity)) {
        return Err(PersistLogError::SecretIdentity);
    }
    Ok(())
}
#[cfg(test)]
mod tests;
