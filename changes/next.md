### Configuration

- [agent-core] new: `[security] check` (default `"off"`) — `"always"` or `"paths"` asks one investigator to check an approved pull request for security before the merge.
- [agent-core] new: `[security] paths` (default: the sandbox, container, control-socket, GitHub, secrets, git-boundary, judges, bus, prompts and build-time paths) — with `check = "paths"`, only a pull request touching one of them is checked.
- [agent-core] new: `[security] agents` (default empty: any free investigator) — the agents that may do the security check.
- [agent-core] new: `[security] document` (default `security/security-threats.md` under AGENTS_HOME) — the threat document the security checker reads.
