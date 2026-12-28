### New features
- [agent] A supervisor with the permission `revive` restarts a daemon that stays silent, through the host helper, and always tells you.

### Configuration
- [agent-core] changed: `[supervisors.NAME] permissions` (default empty) also takes `revive` — lets the supervisor restart a silent daemon through the host helper.
