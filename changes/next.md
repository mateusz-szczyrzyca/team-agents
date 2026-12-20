### New features
- [agent] [agent-core] [agent-runtime] Repository rules files in `AGENTS_HOME/rules/<repo>.toml` are now read at the daemon's start and laid over `agents.toml` for that repository; the daemon copies them to `run-config/rules/` for in-run checks, and `_delegation-check` uses the repository's rules.
