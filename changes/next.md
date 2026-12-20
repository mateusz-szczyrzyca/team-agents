### Enhancements
- [agent-core] A sandboxed run in `writes` or `full` mode cannot create, change or remove the repository rules files under `rules/` or `run-config/rules/`, even when `[sandbox] extra_writable` names them; in `full` mode it can read the copies under `run-config/rules/` but not `rules/`.
