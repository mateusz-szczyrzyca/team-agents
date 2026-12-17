### Bug fixes
- [agent] [agent-core] A member with no item no longer works for long at team start: its first run with no round is stopped after 5 minutes, and it is woken when a round of its own opens.

### Configuration
- [agent-core] new: `[limits] idle_run_minutes` (default `5`) — how long a member's or worker's first run may go on with no round of its own while the team has an open round; `0` gives no bound (the behaviour before).
