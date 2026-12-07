### New features
- [agent] [agent-core] [agent-runtime] `agent log` shows how every command and tool call ended, on a line after the call: the exit code of a command, also `0`, or `failed` with the first line of the error. Example: `result: exit 0 in 5.9s — command: cargo test`, `result: failed, exit 101: error: could not compile — command: cargo build`, and, for a CLI that records no code, `result: ok — tool call: Read /w/a.rs`. Only Codex records an exit code; the others say `ok` or `failed`. A result names the step of its call (`— #3 command: cargo build`), so that two calls with the same text are told apart, and `--grep` finds a result by its code or its word.
- [agent] [agent-runtime] A call that was shown as started and never ended is told when its run is over, as `the call of step N never ended`; an end whose start the CLI did not show is recorded with its call.
- [agent] `agent log --full` prints steps, their results and the messages of the agent with no cut at all.

### Enhancements
- [agent] [agent-core] The line of a command or a tool call in `agent log` carries the number of its step (`#1 command: cargo test`), and the line of its result names the same number, so that two equal commands that end in the other order are told apart.
- [agent-runtime] The arguments of a tool call are no longer cut when the run records them, so `agent log --full` shows them whole and a masked value cannot be cut in half before it is masked.
- [agent] [agent-core] A command in `agent log`, in the story of a round and in `agent debug` is printed whole on one line, its line breaks shown as `\n`; it is cut only above 2000 characters, and the line says how many were left out.
- [agent] [agent-core] [agent-runtime] `agent log --round … --json` carries a result as fields: `call`, `outcome`, `exit_code` (empty when the CLI records none), `duration_ms` and `failure`. A history written before this version reads as it did, without results.
- [agent-web] The web views of what a run does now count the end of a call as a step of its own (`result`) instead of failing to know it.
