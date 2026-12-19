### New features

- [agent-core] An item's progress keeps the security check of the item's reviewed tip: the checker's task and agent and the state of the check (`running`, `passed`, `skipped`, `blocked`, `asking_human` with its question for the human, `allowed`, `refused`); reopening a review or starting a fix pass clears the check.
- [agent] [agent-core] [agent-runtime] [agent-web] The security checker has a role of its own, `security`: its task is not one of the round's reviews and its verdict is not one of the approvals. An older `state.json` has no recorded check and loads as "no check"; with the default `[security] check = "off"` nothing is asked and approved items merge as before.
