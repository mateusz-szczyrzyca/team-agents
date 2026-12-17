### Bug fixes
- [agent] [agent-core] [agent-runtime] Saving `agents.toml` with an editor no longer breaks the commit guard of running agents ("Permission denied"); runs now judge commits by the configuration the daemon runs with, which changes at the daemon's next start.
