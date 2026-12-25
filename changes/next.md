### New features
- [agent] [agent-core] `agent resource run <name> -- <command>` runs a command with a shared device, one task at a time, under the lock of the harness.

### Enhancements
- [agent] [agent-core] [agent-runtime] Record `resource_acquired`, `resource_released` (with `held_seconds`), and `resource_wait_refused` in daemon history (migration 098) and document them under `Shared devices` in `README.long.md`.
