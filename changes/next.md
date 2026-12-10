### Bug fixes
- [agent] [agent-runtime] A member whose worktree still had a finished revert or cherry-pick no longer waits forever for its next item: the daemon clears it and warns once when it cannot.
