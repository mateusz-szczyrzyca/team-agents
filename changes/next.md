### Bug fixes
- [agent] The daemon writes down when a look at the worktree of a task finished, and the test of the reminder to commit waits for that look instead of racing with it; before, it failed now and then.
