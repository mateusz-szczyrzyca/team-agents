### New features
- [agent] [agent-core] Below `disk.low_free_gb` with `disk.reclaim` on, the idle scan removes a finished team at once with the reason `low disk space`, even when `idle_team_minutes` is `0`; unfinished or held teams stay, and `reclaim = false` keeps the old idle wait.

### Configuration
- [agent] [agent-core] changed: `[limits] idle_team_minutes` (default `120`) — setting it to `0` no longer retains finished teams indefinitely when `[disk] reclaim` is on and free space is below `disk.low_free_gb`; such a team without a hold is removed at once, so set `[disk] reclaim = false` as well to retain teams indefinitely.
