### New features
- [agent] [agent-core] A failed `before_task_closes` check with `on_fail = "follow_up_task"` starts a new team in the same repository with the same agents, whose task list is the file named by `follow_up` with the check's output quoted; the accepting team is then done.
- [agent] [agent-core] A follow-up team starts from the base commit whose checks failed, not from the stale base branch of the checkout.
- [agent] [agent-core] A failed closing check on a follow-up team asks you instead of starting another follow-up, and a follow-up that cannot be started asks you with the reason.
