### New features
- [agent] [agent-core] The gate counts the tests: a round that runs fewer tests than it has, or removes a test of the base, is sent back with the counts and the names.
- [agent-runtime] Verification output is captured directly by the daemon.

### Configuration
- [agent-core] new: `[verify] census` (default `"off"`) — `"nextest"` compares the tests listed at the base and at the tip with the tests the gate ran.
