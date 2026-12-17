### Bug fixes
- [agent] [agent-core] [agent-runtime] A check or gate checkout cut off by a daemon stop no longer stays in the agents' home for good (5–12 GB each): the daemon removes it at its next start, and a task's checkouts go when the task ends.
