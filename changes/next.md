### Bug fixes
- [agent] Removing a team, by `agent remove` or as idle, also deletes the task directories of the pool workers that worked for it; before, they stayed in `tasks/` for good.