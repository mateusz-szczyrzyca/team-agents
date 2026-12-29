### New features
- [agent] [agent-core] [agent-runtime] An authenticated supervisor's hostctl action, including `status`, `notify`, `restart` and `rebuild` outcomes, is written in the room for everyone to see.

### Enhancements
- [agent] [agent-core] [agent-runtime] Action: Upgrade and restart the host `agent-hostctl.service` before restarting supervisor clients and containers; old tokenless clients fail when supervisors exist, and older services reject the new `token` field.
