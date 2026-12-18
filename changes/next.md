### Enhancements

- [agent] [agent-core] [agent-runtime] `agent sandbox-exec` takes `--cgroup <dir>`: it moves itself into that cgroup before it applies its rules and starts the program, and fails without starting it when it cannot.
