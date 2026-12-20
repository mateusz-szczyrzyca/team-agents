### New features
- [agent-core] The configuration parser validates a repository's rules file (`AGENTS_HOME/rules/<repo>.toml`) and lays it over `agents.toml` key by key, keeping one effective configuration per repository; the daemon does not read `rules/` at runtime yet.

### Configuration
- [agent-core] changed: in the effective configuration, `[repos.NAME] base_branch` and `gate` may come from either `agents.toml` or `[repo]` of `rules/<repo>.toml`; a key set in both files is refused, and a key set in neither is refused as before (the daemon does not read `rules/` yet).
