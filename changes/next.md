### Bug fixes
- [agent] `agent stop <task>` of a worker's task stops the worker's run and its request goes to another worker or back to its requester; before, the command answered that the task is a worker's task and did nothing.
