### New features
- [agent-runtime] Supervisor token storage: a configured supervisor's token lives in its own private directory under `AGENTS_HOME/supervisors/`, each token file is replaced atomically, and the directory of a supervisor no longer configured is removed. Daemon startup wiring follows in part 3.1b.
