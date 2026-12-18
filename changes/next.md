### Bug fixes
- [agent] [agent-core] [agent-runtime] A worker's run that lasts past `[workers] seconds` is stopped when it gets there and its request goes to another worker; before, the limit was only judged after the run ended, so a run that never ended was never stopped.

### Configuration
- [agent] [agent-core] [agent-runtime] changed: `[workers] seconds` (default `0`, no limit) — a worker's run that reaches the limit is stopped while it runs and counts as a wrong result; before, the limit was only judged after the run ended.
