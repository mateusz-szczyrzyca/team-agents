### New features
- [agent] `agent supervise --name NAME --hostctl FILE` runs a configured supervisor: it wakes on questions, merged rounds, notification files, a silent daemon and every hour, and tells the human once when its hourly limit holds the queue back.

### Configuration
- [agent-core] new: `[supervisors.NAME] stall_minutes` (default `30`), `runs_per_hour` (default `6`) and `run_minutes` (default `20`), each at least 1 — when a supervisor is woken about an idle round, how many runs an hour it may make and how long one may last.
