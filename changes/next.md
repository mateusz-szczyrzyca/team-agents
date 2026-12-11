### Enhancements
- [agent] [agent-runtime] The gate runs on a fresh checkout of the commit it judges, in the sandbox: files outside the commit, a build left by an earlier commit, or a change of the worktree during the gate no longer change its result.

### Configuration
- [agent-core] new: `[verify] sandbox` (default `true`) — run the gate and the checks in the sandbox.
- [agent-core] new: `[verify] keep_target` (default `false`) — keep one build directory per task between its gates.
