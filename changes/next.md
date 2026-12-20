### New features
- [agent-core] The configuration parser lays a repository's rules file (`AGENTS_HOME/rules/<repo>.toml`) over `agents.toml` key by key and keeps one effective configuration per repository.

### Configuration
- [agent-core] changed: `[repos.NAME] base_branch` and `gate` may also be set in `rules/<repo>.toml` `[repo]`; a key set in both files is refused, and a key set in neither is refused as before.
