### New features
- [agent] [agent-core] Below `disk.low_free_gb` with `disk.reclaim` on, the idle scan removes a finished team at once with the reason `low disk space`, even when `idle_team_minutes` is `0`; unfinished or held teams stay, and `reclaim = false` keeps the old idle wait.
