### New features
- [agent] [agent-core] [agent-runtime] With `[security] level = "strict"`, a split investigation on Codex can run only the programs you allow through execve/execveat, with a read-only worktree. Allowed programs can still load readable code, including files the run writes.

### Configuration
- [agent] [agent-core] [agent-runtime] changed: `[security] level` (default `"normal"`) — `"strict"` now selects the reader filesystem profile for Codex split investigations; other runs keep their usual rules.
- [agent] [agent-core] [agent-runtime] changed: `[security] reader_programs` (default `["sh", "cat", "head", "tail", "grep", "rg", "ls", "wc", "cut", "sort", "uniq", "nl", "tr", "diff", "find", "sed", "od", "date", "git"]`) — supplies the reader's execve/execveat allowlist alongside Codex helpers and required loaders.
