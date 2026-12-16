### Enhancements
- [agent] [agent-core] With `[verify] gates_at_once` above 1, a gate no longer waits for another gate's tests before it starts: it builds and lints beside it, and a gate that fails formatting or lints is answered at once.

### Configuration
- [agent-core] new: `[verify] gates_at_once` (default `1`, 1 to 3) — how many gates of different tasks the daemon runs at once; their tests still run one at a time on the machine.
