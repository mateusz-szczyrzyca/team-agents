### Enhancements
- [agent-core] A plan step can name the steps it waits for with an `After:` line.

### Configuration
- [agent-core] new: `[workers] steps_per_task` (default `2`) — how many `By: worker` steps of one task are out with workers at once; `0` turns the harness's giving out off.
- [agent-core] new: `[workers] step_wait_minutes` (default `30`) — how long a step waits for a free worker before it goes back to its holder; `0` never.
