### New features
- [agent] [agent-core] The checks of `[repo.stages] after_pr_published` run on each tip pushed to a pull request, while it is reviewed; the merge waits for them at the approved tip, and a failed check sends the round to a fix pass with the check's output as its finding.
