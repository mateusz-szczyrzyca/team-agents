### New features
- [agent] [agent-runtime] An agent's run may ask the daemon only for the gate of its own task: any other request from a run (stop, say, answer, remove, another task's gate) is refused and logged.

### Configuration
- [agent-core] new: `[control] require_token` (default `false`) — `true` refuses requests of the command line and the dashboard that do not carry the owner's token from `AGENTS_HOME/control.token`.
