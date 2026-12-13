### Bug fixes
- [agent] [agent-core] A team member whose round went past `[limits] round_minutes` a second time in the same round, with no `[replacement]` agent free, is no longer handed to its lead, which cannot write its worktree in a `per-item` team or under a sandbox: the task is stopped and its questions file asks you whether the same agent gets one more session or the task stays stopped.
