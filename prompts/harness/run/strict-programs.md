# Strict reader programs

This run uses the strict reader filesystem profile. These canonical files are allowed to execute through
`execve` and `execveat`, including the CLI, its helpers, the bus relay and dynamic loaders:

{{programs}}

Unresolved program names are omitted. Program directories are closed to reading; the worktree and git storage
are read-only. The task folder permits writes without removal. An allowed program can still interpret or load
any readable code, including files this run writes. This profile restricts the filesystem, not actions requested
through the daemon or bus sockets. A multicall executable permits its other applets under the same file rights.
