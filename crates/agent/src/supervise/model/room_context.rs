//! Retained room snapshots in the wake files of assigned supervisor runs.
use agent_core::state::RoomEntry;
use agent_core::supervise::WakeEvent;
use agent_runtime::history::RoomContext;

/// Keeps legacy wake contents unchanged when no room context is supplied.
pub(super) fn render_wake_contents(
    events: &[WakeEvent],
    documents: &str,
    room: Option<&RoomContext>,
) -> Result<String, serde_json::Error> {
    render_wake_slices(events, documents, room.map(|r| (r.preceding(), r.turn())))
}
/// Renders the authenticated assignment using the same metadata-preserving format.
pub(super) fn render_wake_slices(
    events: &[WakeEvent],
    documents: &str,
    room: Option<(&[RoomEntry], &[RoomEntry])>,
) -> Result<String, serde_json::Error> {
    let mut body = format!(
        "# Wake events\n\n{}\n\n{}",
        super::render_event_lines(events),
        documents
    );
    if let Some((preceding, turn)) = room {
        body.push_str("\n\n# Room context\n\n## Before the turn\n\n");
        append_entries(&mut body, preceding)?;
        body.push_str("\n## Turn entries\n\n");
        append_entries(&mut body, turn)?;
    }
    Ok(body)
}

/// Single-line JSON preserves authorship and keeps posted fences inside the text.
fn append_entries(body: &mut String, entries: &[RoomEntry]) -> Result<(), serde_json::Error> {
    body.push_str("```json\n");
    for entry in entries {
        body.push_str(&serde_json::to_string(entry)?);
        body.push('\n');
    }
    body.push_str("```\n");
    Ok(())
}

#[cfg(test)]
mod tests;
