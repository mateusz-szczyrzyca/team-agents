### Configuration
- [agent] [agent-runtime] `AGENTS_PROMPTS_DIR` chooses the directory of the prompt files for `agent daemon` (overridden by `--prompts-dir`), `agent guard-commit`, and `agent checkpoints` (default `$AGENTS_HOME/prompts`; relative paths are refused), and the daemon passes the resolved directory to every run as `AGENTS_PROMPTS_DIR`.
