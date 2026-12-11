### New features
- [agent] [agent-core] A round that removes a test its merge base had is sent back to the team with the name of each removed test; only the human can allow it, as for a changed test. The base's tests are listed once per commit, with `[verify] census = "nextest"`.

### Configuration
- [agent-core] changed: `[verify] census = "nextest"` also compares the tests of the merge base with the tip: a removed test sends the round back.
