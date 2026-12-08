### Bug fixes
- [agent] [agent-core] [agent-runtime] A restart after the daemon was down no longer hands a task over as overdue: the time the daemon was not running is not counted in `[limits] round_minutes`.
