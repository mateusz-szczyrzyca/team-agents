### New features
- [agent] [agent-core] [agent-runtime] A failed `after_pr_merged` check can now ask you (`on_fail = "ask_human"`): the lead's questions offer `a)` to run the failed checks again and `b)` to do nothing. Until `c <text>` is added, `follow_up_task` acts as `notify`.
### Bug fixes
- [agent] A failing `ask_human` `after_pr_merged` check that ends after its question was asked is now told to you once as a notice; before, it was kept without being shown, and a dismissed question dropped it.
