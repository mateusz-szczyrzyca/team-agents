### New features
- [agent] [agent-core] The checks of `[repo.stages] after_pr_merged` run on the merge commit right after the harness merges a pull request, sandboxed like the gate; a failed check is told to the human in a notification and nothing is undone.
