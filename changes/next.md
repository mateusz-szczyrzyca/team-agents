### Bug fixes
- [agent] [agent-core] An overdue team member that no `[replacement]` agent can take is no longer handed to its lead when the lead cannot use the work (a `per-item` team, or `[sandbox] mode` other than `off`): it gets one new session of its own, on its own worktree, briefed that its round went over `[limits] round_minutes`.
- [agent] [agent-core] A briefing of a new session given for an overdue round names the round, its item and the limit it went past.
