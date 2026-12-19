### New features
- [agent] [agent-core] `agent status` shows a round's security check: running, passed, blocked, waiting for you, or waiting for a free checker.
- [agent] [agent-core] [agent-runtime] With `[security] check = "paths"`, an approved pull request whose diff touches no path of `[security] paths` is not sent to a security checker: the log says so with `security_check_skipped`.

### Configuration
- [agent] [agent-core] changed: `[security] check = "paths"` (default `"off"`) — an approved pull request is checked only when its diff touches a path of `[security] paths`; before, `"paths"` checked every approved pull request.
