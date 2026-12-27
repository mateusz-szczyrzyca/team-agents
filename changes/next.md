### New features
- [agent] [agent-core] [agent-runtime] A supervisor's model runs in the full sandbox with the team-agents skills, your documents and its own notes and decision log.
### Enhancements
- [agent] [agent-runtime] `agent supervise --cgroup-base DIR` selects the cgroup v2 base of its model runs; a base without `cgroup.controllers` is refused.
### Configuration
- [agent] [agent-runtime] changed: `[limits] run_memory_max_mib`, `[limits] run_cpu_percent` and `[limits] run_tasks_max` (default `0`) — they now also bound each supervisor model run, and `agent supervise` refuses to start when its cgroup base or tree cannot be set up.
