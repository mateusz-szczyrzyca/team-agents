### Enhancements
- [agent] [agent-core] [agent-runtime] The bus of a sandboxed agent now runs outside its sandbox, started by the daemon; the agent reaches it through a socket of its own.
- [agent] A bus that stops answering with an error ends only its own connection, and the next connection gets a fresh bus; a socket left by a killed daemon no longer blocks the next start of the run.
- [agent] **Action:** a run that was already in progress when the daemon was upgraded has no hosted bus until it is started again; the human is told with the notice of a run without tools.
