### Bug fixes
- [agent] [agent-core] [agent-runtime] A round that waits for nothing (no run going, nobody owes a step) is woken by the daemon after 5 minutes instead of standing still until the human steps in.

### Configuration
- [agent] [agent-core] new: `[watchdog] nothing_wake_minutes` (default `5`) — how long a round that waits for nothing stands before the daemon wakes a sleeping member of it (else its lead).
