### New features
- [agent] [agent-runtime] An agent's run may ask the daemon only for the gate of its own task: any other request from a run (stop, say, answer, remove, another task's gate) is refused and logged.

### Configuration
- [agent-core] new: `[control] require_token` (default `false`) — `true` refuses requests of the command line and the dashboard that do not carry the owner's token from `AGENTS_HOME/control.token`.

### Enhancements
- [agent-runtime] A run's token is removed from its raw output and its outcome when the run ends: each occurrence is replaced by `[REDACTED]`, so a debug bundle holds no run token.
- [agent] [agent-runtime] A daemon that died during a run no longer leaves the run's token in its output: its next start replaces the token with `[REDACTED]` and removes the file `AGENTS_HOME/run-tokens/<run>.token`, which holds the token only while the run goes.
