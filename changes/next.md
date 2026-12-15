### Enhancements
- [agent-core] [agent-runtime] **Action:** a sandboxed agent no longer uses the CLI's default directory (e.g. `~/.claude`): set `CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `GEMINI_CLI_HOME` or, for opencode, `XDG_CONFIG_HOME`, `XDG_DATA_HOME` and `XDG_STATE_HOME` in `[accounts.NAME.env]` and log in there once; without it the agent's task does not start.
