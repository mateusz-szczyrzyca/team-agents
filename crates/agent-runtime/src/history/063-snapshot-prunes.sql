-- Version 63: the prunes of snapshots. When the daemon removes the numbered snapshots of a task (the ones beyond
-- `[snapshot] keep`, or all of a round that was merged) it marks the rows of the `snapshots` table it removed: when, and why.
-- The row stays, so a record that names a pruned snapshot is shown as pruned; `agent status` counts the ones that are not.
ALTER TABLE snapshots ADD COLUMN pruned_at TEXT;
ALTER TABLE snapshots ADD COLUMN prune_reason TEXT CHECK (
    prune_reason IS NULL OR prune_reason IN ('beyond_keep', 'round_merged', 'merged_earlier')
);
