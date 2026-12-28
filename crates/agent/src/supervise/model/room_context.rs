//! Opt-in room data for wake files; the active event path supplies no room yet.
use agent_core::supervise::WakeEvent;
use agent_runtime::history::RoomContext;

/// Keeps legacy wake contents unchanged when no room context is supplied.
pub(super) fn render_wake_contents(
    events: &[WakeEvent],
    documents: &str,
    _room: Option<&RoomContext>,
) -> Result<String, serde_json::Error> {
    Ok(format!(
        "# Wake events\n\n{}\n\n{}",
        super::render_event_lines(events),
        documents
    ))
}

#[cfg(test)]
mod tests;
