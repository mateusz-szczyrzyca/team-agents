### Bug fixes

- [agent] [agent-core] [agent-runtime] A sandboxed agent can no longer make the daemon run its code by changing its worktree's .git: the daemon's git follows only the git directory it created, and a changed one fails the task.
