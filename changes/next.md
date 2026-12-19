## Next release

### New features
- [agent] `agent status` shows a round's security check: running, passed, blocked, waiting for you, or waiting for a free checker.
- [agent] With `[security] check = "paths"`, an approved pull request whose diff touches no path of `[security] paths` is not sent to a security checker: the log says so with `security_check_skipped`.
