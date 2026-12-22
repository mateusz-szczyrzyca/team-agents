### New features
- [agent] [agent-core] When every item of a team is merged and its repository has `[repo.stages] before_task_closes` checks, the team is accepting instead of done: the checks run on the base branch, and the team is done only when they pass; a failed check is told to you and runs again when the base branch moves.
