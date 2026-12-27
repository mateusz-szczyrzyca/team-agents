### New features
- [agent] [agent-core] [agent-runtime] A supervisor's model runs in the full sandbox with the team-agents skills, your documents and its own notes and decision log.

### Enhancements
- [agent] [agent-runtime] `agent supervise --cgroup-base DIR` selects the cgroup v2 base of its model runs; a base without `cgroup.controllers` is refused.
