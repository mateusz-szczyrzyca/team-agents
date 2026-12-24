### New features
- [agent] [agent-core] `agent hostctl serve --config hostctl.toml` runs on the host as a small service with fixed verbs (status, restart, rebuild, notify) for a sandboxed supervisor; nothing it does comes from the client but the verb.
