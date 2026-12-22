### New features
- [agent] [agent-core] A `before_task_starts` check with `wait = true` does not refuse `agent run`: the team is created and waits, its check runs again every `retry_minutes`, and the work starts when it passes; `agent status` shows what the team waits for.
