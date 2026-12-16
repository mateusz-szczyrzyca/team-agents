//! Pool request metadata and availability from one bus snapshot per page.
use agent_core::ids::AgentName;
use agent_core::state::Timestamp;
use agent_runtime::history::{ReadError, Reader};

/// Counts worker runs, including repeated runs of one task, within the preceding day.
#[cfg_attr(not(test), expect(dead_code, reason = "wired with the pool block in GREEN"))]
fn recent_counts(_reader: &Reader, workers: &[AgentName], _now: Timestamp) -> Result<Vec<usize>, ReadError> {
    Ok(vec![0; workers.len()])
}

#[cfg(test)]
mod tests;
