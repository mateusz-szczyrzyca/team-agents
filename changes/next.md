### New features

- [agent] [agent-core] [agent-runtime] A repository can choose the directories of a worktree that the cleanup removes in `[repo] build_dirs` of `rules/<repo>.toml` (or `[repos.<repo>]` in `agents.toml`): each a relative path with no `..`; the default keeps `["target"]`, and `[]` removes nothing.

### Configuration

- [agent-core] new: `[repo] build_dirs` (also `[repos.<repo>]` in `agents.toml`; default `["target"]`) — relative directories of a worktree that the round-close and low-disk cleanup removes; each a relative path with no `.` or `..` segment; `[]` removes nothing.
