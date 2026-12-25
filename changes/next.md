### Enhancements
- [agent] `agent status` and `agent status --running` show `security: strict` when strict security is configured.

### Configuration
- [agent-core] new: `[security] level` (default `"normal"`; `"strict"` turns on the security level's policies, needs `[sandbox] mode = "full"`) and `[security] reader_programs` (the programs coordinators and investigators may run under `strict`).
