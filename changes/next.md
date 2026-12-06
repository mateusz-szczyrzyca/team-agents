## Enhancements
- [agent-core] A plan step can name the steps it waits for with an After: line

## Configuration
- [agent-core] new: `[workers] steps_per_task` (default `2`) — maximum number of steps a worker task can execute; `0` means unlimited
- [agent-core] new: `[workers] step_wait_minutes` (default `30`) — how long a worker step may wait for dependencies before timing out; `0` means no wait limit