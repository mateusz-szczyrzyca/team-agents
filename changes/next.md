### New features
- [agent] [agent-core] [agent-runtime] A gate that fails after a member's run has ended can be read by a worker first: the worker reports the failing tests and checks, and the member is told to wait for that report instead of reading the whole log.

### Configuration
- [agent-core] new: `[workers] gate_triage` (default `false`) — when `true`, a worker reads the log of a failed gate that ended after its member's run and reports the failures to the member.