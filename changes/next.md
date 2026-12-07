### New features
- [agent] [agent-core] [agent-runtime] The daemon removes old snapshots of a task's worktree, so a repository no longer grows without bound: after each new snapshot of a task only the newest `[snapshot] keep` (default `3`) of that task in the round stay. **Action:** the snapshots of rounds merged before this version are removed once, at the first start of the daemon, and the log says how many; who wants more than three per task sets `[snapshot] keep`.
- [agent] [agent-runtime] When a round is merged, every snapshot of it is removed. A round closed in another way (abandoned, stopped, its team failed) keeps all of its snapshots, since they may hold the only copy of uncommitted work.
- [agent] [agent-runtime] `agent status <task>` says how many snapshots the task has, kept and pruned, e.g. `snapshots: 3 kept, 5 pruned`; `agent status <round>` shows a pruned last snapshot as `pruned (round_merged)` or `pruned (beyond_keep)`.

### Enhancements
- [agent] A snapshot that cannot be removed is logged as `snapshot_failed` and tried again at the next snapshot of the task or the next start of the daemon; it never fails a run, a merge or the start of the daemon.

### Configuration
- [agent-core] new: `[snapshot] keep` (default `3`) — how many of the newest snapshots of a task stay in a round; the older ones are removed. `0` is refused when the configuration is read, because a briefing is built from the newest snapshot.
