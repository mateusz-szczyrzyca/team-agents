### New features

- [agent] [agent-core] [agent-runtime] An agent whose sandbox is `"writes"` or `"full"` now runs so that its CLI and everything it starts write (and in full mode read) only in its task's places (Linux Landlock); `agent status <task>` and `agent debug` show which protections hold.
- [agent] [agent-core] [agent-runtime] A sandboxed agent on a kernel or system without the needed Landlock does not start: its task fails with a message that says what is missing and how to turn the sandbox off for that agent.
