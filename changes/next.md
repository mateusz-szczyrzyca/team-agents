### New features
- [agent] [agent-core] The gate counts the tests: a round whose test run count differs from its non-ignored tests is sent back with the counts.
- [agent-runtime] **Action:** the history database is upgraded when the daemon starts and an older daemon cannot open it afterwards: back it up first.

### Configuration
- [agent-core] new: `[verify] census` (default `"off"`) — `"nextest"` compares the non-ignored tests listed at the tip with the tests the gate ran.
