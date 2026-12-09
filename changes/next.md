### Configuration

- [agent-core] new: `[sandbox] mode` (default `"off"`) — `"writes"` lets an agent's run write only in its task's places, `"full"` also read only there (Linux Landlock); read and checked at load, the daemon does not apply it yet.
- [agent-core] [agent-runtime] [agent-web] new: `[sandbox] extra_writable` (default `[]`) — more paths, absolute or under `~`, a sandboxed run may write; a path that does not exist is refused at load.
- [agent-core] [agent-runtime] [agent-web] new: `[sandbox] extra_readable` (default `[]`) — more paths a run in full mode may read; a path that does not exist is refused at load.
- [agent-core] new: `[agents.NAME] sandbox` (also `[investigators.NAME]`, default: `[sandbox] mode`) — the sandbox mode of one agent.
