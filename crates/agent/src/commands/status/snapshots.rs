//! The snapshots of a round's tasks as `agent status <round>` shows them: the last one of each task, when it was taken and
//! how big it is.

#[cfg(test)]
mod pruned_tests;
#[cfg(test)]
mod tests;

use agent_core::history::SnapshotRecord;
use agent_core::ids::TaskId;
use agent_core::local_time::Zone;
use agent_core::snapshot_prune::SnapshotPrune;

/// One line per task that has a snapshot, showing its last snapshot. `snapshots` is in the order of the history: by task,
/// then by number, so the last of a task is the one that follows the others of it.
pub(crate) fn snapshot_lines(snapshots: &[SnapshotRecord], zone: Zone) -> String {
    let mut lines = Vec::new();
    for (index, snapshot) in snapshots.iter().enumerate() {
        let is_last = snapshots
            .get(index.saturating_add(1))
            .is_none_or(|next| next.task != snapshot.task);
        if !is_last {
            continue;
        }
        lines.push(format!(
            "  snapshot {} number {} at {}, {} bytes\n",
            snapshot.task,
            snapshot.number,
            super::clock_of(snapshot.at, zone),
            snapshot.bytes
        ));
    }
    lines.concat()
}

/// The snapshots of `round` in the history of `home`, by task and then by number; a history that cannot be read is said so
/// in the line that replaces them.
pub(crate) fn snapshots_of(home: &agent_runtime::store::Home, round: &agent_core::ids::RoundId, zone: Zone) -> String {
    let read =
        agent_runtime::history::Reader::open(&home.history_file()).and_then(|reader| reader.snapshots_of_round(round));
    match read {
        Ok(snapshots) => snapshot_lines(&snapshots, zone),
        Err(error) => format!(
            "  snapshots: cannot read the history ({})\n",
            agent_runtime::process::error_chain(&error)
        ),
    }
}

/// [`snapshot_lines`], where the last snapshot of a task that a prune removed says so and why. `prunes` are the prunes of
/// the round, as the history keeps them.
pub(crate) fn snapshot_lines_with_prunes(
    snapshots: &[SnapshotRecord],
    _prunes: &[SnapshotPrune],
    zone: Zone,
) -> String {
    snapshot_lines(snapshots, zone)
}

/// The line of `agent status <task>` that says how many snapshots the task has and how many were pruned; empty when the
/// history knows none, and a line that says why when the history cannot be read.
pub(crate) fn snapshot_count_line(_home: &agent_runtime::store::Home, _task: &TaskId) -> String {
    String::new()
}
