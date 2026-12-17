### New features
- [agent-runtime] Worker-request outcomes can now be read from history in write order, skipping incomplete records without changing the database.

### Configuration
- [agent-core] new: `[workers] judge_last` (default `10`) — how many of a worker's latest results the pool looks at to tell whether it works well; `0` turns the judgement off.
- [agent-core] new: `[workers] poor_percent` (default `50`, from `1` to `100`) — a worker with at least this share of bad results among those is served only when no other worker fits.