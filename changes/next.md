### New features
- [agent-core] `agent supervise --name NAME` runs a configured supervisor: it wakes on questions, notices, merges, stalls, a silent daemon and every hour.

### Configuration
- [agent-core] new: `[supervisors.NAME] stall_minutes` (default `30`), `runs_per_hour` (default `6`) and `run_minutes` (default `20`), each at least 1 — when a supervisor is woken about an idle round, how many runs an hour it may make and how long one may last.
