### New features
- [agent] [agent-core] The gate counts the tests: a round whose test run count differs from its non-ignored tests is sent back with the counts.
- [agent-runtime] Verification output is captured directly by the daemon; the history upgrade preserves existing logs and admits census warnings.

### Configuration
- [agent-core] new: `[verify] census` (default `"off"`) — `"nextest"` compares the non-ignored tests listed at the tip with the tests the gate ran.
