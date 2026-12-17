### New features
- [agent-core] [agent-runtime] The agents' runs can be given read-only GitHub access, or none: they can no longer push or write on GitHub with the harness's token.

- [agent] Command checks use the same GitHub access policy as agent runs.
- [agent-runtime] Debug summaries show agent GitHub access and warn when agents inherit the daemon's token.
- [agent-web] Configuration status explains when read-only GitHub access is missing its token.

### Configuration
- [agent-core] new: `[github] agent_access` (default `"inherit"`) — `"read"` gives runs only `github_read_token` and no credentials of the user, `"none"` no GitHub token at all.
- [agent-core] new: `github_read_token` in secrets.toml — the read-only token runs get with `agent_access = "read"`.
