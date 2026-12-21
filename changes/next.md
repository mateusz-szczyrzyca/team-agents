### New features
- [agent] [agent-core] [agent-runtime] The checks of `[repo.stages] before_pr_published` run inside every gate, after the repository's gate command passed and in the same checkout; the first failed check fails the gate, and `agent gate` names it.
