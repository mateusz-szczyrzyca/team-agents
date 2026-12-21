### New features
- [agent] [agent-core] [agent-runtime] When a failed `[repo.stages] after_pr_published` check holds an approved pull request at the fix-pass limit, the lead's questions file asks you whether to merge it: answer `a` to allow the merge, `b` to refuse it. A refusal sends the items back to fix with the check's output and renews the fix-pass limit once.
