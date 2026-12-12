### Bug fixes
- [agent] [agent-core] [agent-runtime] A gate that waits in line for the test lock no longer times out for it: the timeout counts only the gate's own work, and a gate that waited too long is ended as "test lock busy", not as a failure that blocks the next gate.
