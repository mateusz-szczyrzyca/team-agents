### New features
- [agent] [agent-core] A failed `before_task_closes` check starts a follow-up team from the file named by `follow_up`, quoting the check's output in its brief. In the question about a failed check, answering `c <text>` starts a follow-up team whose task is your text; the source team closes as accepted by that follow-up.
