### Enhancements
- [agent] [agent-core] [agent-runtime] The daemon keeps gate results, checks, review reports, context snapshots and worker records in `AGENTS_HOME/records/`, outside an agent run's writable places; existing records move there at the first upgraded start.
