### New features
- [agent] [agent-core] A task file may end with an `## Acceptance` section of lines `- <name>: <command>`: they are checks of that team before it is done, run after those of the rules file; `[repo.stages] task_checks = false` refuses them.
