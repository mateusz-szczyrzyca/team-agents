### Bug fixes
- [agent] `agent status`, `--running`, `--investigators` and `agent status <id>` work inside a supervisor's run, where the secrets, the state file and the bus cannot be read; what cannot be read there is named in one line instead of failing the command.
[agent] [agent-runtime]
