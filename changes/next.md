### New features
- [agent] [agent-core] [agent-runtime] A repository's rules can set `size_exclude` in `[repo]` (or `[repos.<repo>]` in `agents.toml`) to choose the path patterns left out of the pull request size count shown in the description, in addition to `[checks] test_paths`.

### Configuration
- [agent] [agent-core] [agent-runtime] new: `[repos.<repo>] size_exclude` (also `[repo] size_exclude` in `rules/<repo>.toml`; default `["*Cargo.lock", "*.snap", "**/tests/", "tests.rs", "**/benches/"]`) — path patterns left out of the pull request size count, in addition to `[repos.<repo>.checks] test_paths`.
