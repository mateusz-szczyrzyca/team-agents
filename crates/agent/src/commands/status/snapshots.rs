//! The snapshots of a round's tasks as `agent status <round>` shows them: the last one of each task, when it was taken and
//! how big it is.

#[cfg(test)]
mod pruned_tests;
#[cfg(test)]
mod tests;

use agent_core::history::SnapshotRecord;
use agent_core::ids::TaskId;
use agent_core::local_time::Zone;
use agent_core::snapshot_prune::{SnapshotCounts, SnapshotPrune};

/// One line per task that has a snapshot, showing its last snapshot. `snapshots` is in the order of the history: by task,
/// then by number, so the last of a task is the one that follows the others of it. The status reads the prunes too (see
/// [`snapshot_lines_with_prunes`]); this form, without any, is what the tests of the lines are written against.
#[cfg(test)]
pub(crate) fn snapshot_lines(snapshots: &[SnapshotRecord], zone: Zone) -> String {
    snapshot_lines_with_prunes(snapshots, &[], zone)
}

/// The lines of the snapshots, where the last snapshot of a task that a prune removed says so and why. `prunes` are the
/// prunes of the round, as the history keeps them; when several prunes name the snapshot, the newest one's reason is shown.
pub(crate) fn snapshot_lines_with_prunes(snapshots: &[SnapshotRecord], prunes: &[SnapshotPrune], zone: Zone) -> String {
    let mut lines = Vec::new();
    for (index, snapshot) in snapshots.iter().enumerate() {
        let is_last = snapshots
            .get(index.saturating_add(1))
            .is_none_or(|next| next.task != snapshot.task);
        if !is_last {
            continue;
        }
        let mark = prunes
            .iter()
            .rev()
            .find(|prune| prune.task == snapshot.task && prune.numbers.contains(&snapshot.number))
            .map_or(String::new(), |prune| format!(", pruned ({})", prune.reason));
        lines.push(format!(
            "  snapshot {} number {} at {}, {} bytes{mark}\n",
            snapshot.task,
            snapshot.number,
            super::clock_of(snapshot.at, zone),
            snapshot.bytes
        ));
    }
    lines.concat()
}

/// The snapshots of `round` in the history of `home`, by task and then by number, with the prunes of the round; a history
/// that cannot be read is said so in the line that replaces them.
pub(crate) fn snapshots_of(home: &agent_runtime::store::Home, round: &agent_core::ids::RoundId, zone: Zone) -> String {
    let read = agent_runtime::history::Reader::open(&home.history_file()).and_then(|reader| {
        let snapshots = reader.snapshots_of_round(round)?;
        let prunes = reader.snapshot_prunes_of_round(round)?;
        Ok::<_, agent_runtime::history::ReadError>((snapshots, prunes))
    });
    match read {
        Ok((snapshots, prunes)) => snapshot_lines_with_prunes(&snapshots, &prunes, zone),
        Err(error) => format!(
            "  snapshots: cannot read the history ({})\n",
            agent_runtime::process::error_chain(&error)
        ),
    }
}

/// The line of `agent status <task>` that says how many snapshots the task has and how many were pruned; empty when the
/// history knows none, and a line that says why when the history cannot be read.
pub(crate) fn snapshot_count_line(home: &agent_runtime::store::Home, task: &TaskId) -> String {
    let read = agent_runtime::history::Reader::open(&home.history_file())
        .and_then(|reader| reader.snapshot_counts_of_task(task));
    match read {
        Ok(counts) if counts == SnapshotCounts::default() => String::new(),
        Ok(counts) => format!("snapshots: {} kept, {} pruned\n", counts.kept, counts.pruned),
        Err(error) => format!(
            "snapshots: cannot be read ({})\n",
            agent_runtime::process::error_chain(&error)
        ),
    }
}
