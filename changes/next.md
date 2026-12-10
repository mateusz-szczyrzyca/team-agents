### Enhancements
- [agent] [agent-core] [agent-runtime] The bus of a sandboxed agent now runs outside its sandbox, started by the daemon; the agent reaches it through a socket of its own.
- [agent] A bus that stops answering with an error ends only its own connection, and the next connection gets a fresh bus; a socket left by a killed daemon no longer blocks the next start of the run.

### Configuration
- Action: a run that was already in progress when the daemon was upgraded has no hosted bus until it is started again; its worktree keeps working without the bus (the notice of a run without tools tells the human).
